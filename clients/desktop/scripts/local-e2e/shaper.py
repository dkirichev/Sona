#!/usr/bin/env python3
"""A bad link for one test instance: point that instance at this instead of the relay.

  shaper.py --tcp 5073 --udp 4474 --relay 127.0.0.1:5072 --relay-quic 4473 \
            --up 800000 [--down 0] [--delay 0] [--conf link.json]

Everything the instance sends to the relay — HTTP, the delivery socket, the call socket,
and the QUIC media path — goes through one bucket of `--up` bits per second with an
unbounded queue behind it (the honest model of a bufferbloated home uplink: nothing is
dropped, everything is late). `--down` shapes the other direction the same way; 0 is
unshaped. `--delay` adds that many milliseconds each way.

The relay advertises its QUIC port in a JSON document fetched over HTTP, so the port in
that document is rewritten on the way through to the one this listens on (same number of
digits, so nothing else about the response changes).

`--conf` names a JSON file re-read four times a second: {"up": bps, "down": bps,
"delay_ms": n, "drop": bool}. A rate of -1 is an outage (everything waits); 0 is
unshaped. With "drop": true an outage is a *dead* network instead of a stalled one:
datagrams in that direction are dropped, not held; TCP connections already open still
wait (as their retransmissions would carry them once the path is back), and ones opened
during it go nowhere. Edit it while a call is running
to make the link collapse and recover — {"up": -1, "down": -1, "drop": true} is a
network gone silent both ways, {"up": -1, "drop": true} an uplink that died alone.

Standard library only.
"""
import argparse
import asyncio
import json
import os
import time


class Link:
    def __init__(self, args):
        self.rate = {"up": args.up, "down": args.down}
        self.delay = args.delay / 1000.0
        self.conf = args.conf
        self.queued = {"up": 0, "down": 0}
        self.drop = False

    def dead(self, direction):
        """Datagrams this way go nowhere: an outage on a network that drops, not queues."""
        return self.drop and self.rate[direction] < 0

    async def watch(self):
        seen = None
        while True:
            await asyncio.sleep(0.25)
            if not self.conf:
                continue
            try:
                stamp = os.stat(self.conf).st_mtime
                if stamp == seen:
                    continue
                seen = stamp
                with open(self.conf) as f:
                    conf = json.load(f)
                self.rate["up"] = conf.get("up", self.rate["up"])
                self.rate["down"] = conf.get("down", self.rate["down"])
                self.delay = conf.get("delay_ms", self.delay * 1000.0) / 1000.0
                self.drop = bool(conf.get("drop", False))
                print(f"[{time.time():.3f}] link: {self.rate} delay {self.delay * 1000:.0f} ms"
                      f"{' drop' if self.drop else ''}", flush=True)
            except (OSError, ValueError):
                pass


class Pipe:
    """One direction: a leaky bucket with no burst credit, then the path's latency.

    A packet goes into the bucket when it arrived, or when the bucket is next free if that
    is later, and is through it when its own bits have been sent — never at whenever the
    loop happens to wake. (Its sleeps wake on whole milliseconds; counted from the wake,
    every packet shorter than that lost the rest of one, and a nominal 8 Mbit/s carried
    about 5 of 1200-byte QUIC packets. Handed on at the wake, packets the loop was late
    for would leave together, faster than the link.)"""

    def __init__(self, link, direction):
        self.link, self.direction = link, direction
        self.queue = asyncio.Queue()
        self.task = asyncio.ensure_future(self.run())

    def push(self, data, deliver):
        self.link.queued[self.direction] += len(data)
        self.queue.put_nowait((data, deliver, asyncio.get_event_loop().time()))

    async def run(self):
        loop = asyncio.get_event_loop()
        free_at = loop.time()
        while True:
            data, deliver, arrived = await self.queue.get()
            through = None
            while True:
                rate = self.link.rate[self.direction]
                if rate < 0:  # outage: nothing is banked for after it
                    await asyncio.sleep(0.02)
                    arrived = loop.time()
                    free_at = max(free_at, arrived)
                    continue
                now = loop.time()
                start = max(free_at, arrived)
                if rate > 0 and start > now:
                    await asyncio.sleep(start - now)
                    continue
                if rate > 0:
                    free_at = start + len(data) * 8.0 / rate
                    through = free_at
                break
            self.link.queued[self.direction] -= len(data)
            at = (through if through is not None else loop.time()) + self.link.delay
            if at > loop.time():
                loop.call_at(at, deliver, data)
            else:
                deliver(data)


async def tcp_side(reader, writer, pipe, rewrite=None):
    try:
        while True:
            data = await reader.read(1200)
            if not data:
                break
            if rewrite:
                data = data.replace(rewrite[0], rewrite[1])
            pipe.push(data, lambda d: None if writer.is_closing() else writer.write(d))
    except (ConnectionError, asyncio.CancelledError):
        pass
    finally:
        # Let what is queued leave before closing the far side.
        async def close_later():
            await asyncio.sleep(0.2)
            while pipe.queue.qsize():
                await asyncio.sleep(0.1)
            try:
                writer.close()
            except Exception:
                pass

        asyncio.ensure_future(close_later())


def tcp_handler(link, relay, rewrite):
    async def handle(client_reader, client_writer):
        # A connection opened into a dead network never reaches the far end: its SYN is
        # lost, and so are the retries. (The kernel here has already completed the
        # handshake locally, so it is the bytes that go nowhere.) Without this every
        # attempt made during an outage was replayed to the relay when the link came back
        # — a burst no real network produces, and one that trips the relay's rate limits.
        if link.dead("up") or link.dead("down"):
            try:
                while await client_reader.read(4096):
                    pass
            except (ConnectionError, asyncio.CancelledError):
                pass
            client_writer.close()
            return
        try:
            relay_reader, relay_writer = await asyncio.open_connection(*relay)
        except OSError:
            client_writer.close()
            return
        # One pipe per connection and direction, all drawing on the same link rate would
        # each get the whole of it; share one bucket across everything instead.
        await asyncio.gather(
            tcp_side(client_reader, relay_writer, link.up),
            tcp_side(relay_reader, client_writer, link.down, rewrite),
        )

    return handle


class Front(asyncio.DatagramProtocol):
    """The instance's QUIC socket talks to this; `Back` talks to the relay."""

    def __init__(self, link):
        self.link, self.client, self.back, self.transport = link, None, None, None

    def connection_made(self, transport):
        self.transport = transport

    def datagram_received(self, data, addr):
        self.client = addr
        if self.link.dead("up"):
            return
        if self.back and self.back.transport:
            self.link.up.push(data, self.back.transport.sendto)


class Back(asyncio.DatagramProtocol):
    def __init__(self, link, front):
        self.link, self.front, self.transport = link, front, None

    def connection_made(self, transport):
        self.transport = transport

    def datagram_received(self, data, _addr):
        front = self.front
        if self.link.dead("down"):
            return
        if front.client:
            self.link.down.push(data, lambda d: front.transport.sendto(d, front.client))


async def report(link):
    while True:
        await asyncio.sleep(5)
        up = link.queued["up"]
        if up > 2000:
            rate = link.rate["up"]
            wait = f", {up * 8.0 / rate:.1f} s behind" if rate > 0 else ""
            print(f"[{time.strftime('%H:%M:%S')}] uplink queue {up // 1000} kB{wait}", flush=True)


async def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawTextHelpFormatter)
    p.add_argument("--tcp", type=int, required=True, help="port to listen on for HTTP/WebSocket")
    p.add_argument("--udp", type=int, help="port to listen on for QUIC")
    p.add_argument("--relay", default="127.0.0.1:5072", help="the relay's host:port")
    p.add_argument("--relay-quic", type=int, default=4473, help="the relay's QUIC port")
    p.add_argument("--up", type=int, default=0, help="uplink bits per second (0 = unshaped)")
    p.add_argument("--down", type=int, default=0, help="downlink bits per second (0 = unshaped)")
    p.add_argument("--delay", type=float, default=0, help="one-way latency, ms")
    p.add_argument("--conf", help="JSON file to re-read for live changes")
    args = p.parse_args()

    host, port = args.relay.rsplit(":", 1)
    link = Link(args)
    link.up, link.down = Pipe(link, "up"), Pipe(link, "down")
    rewrite = None
    if args.udp:
        was, now = str(args.relay_quic).encode(), str(args.udp).encode()
        assert len(was) == len(now), "the two QUIC ports must have the same number of digits"
        rewrite = (b'"port":' + was, b'"port":' + now)
    loop = asyncio.get_event_loop()
    await asyncio.start_server(tcp_handler(link, (host, int(port)), rewrite), "127.0.0.1", args.tcp)
    if args.udp:
        front = Front(link)
        await loop.create_datagram_endpoint(lambda: front, local_addr=("127.0.0.1", args.udp))
        back = Back(link, front)
        await loop.create_datagram_endpoint(lambda: back, remote_addr=(host, args.relay_quic))
        front.back = back
    print(f"shaper: http://127.0.0.1:{args.tcp} -> {args.relay}, up {args.up} bit/s", flush=True)
    await asyncio.gather(link.watch(), report(link))


if __name__ == "__main__":
    try:
        asyncio.run(main())
    except KeyboardInterrupt:
        pass
