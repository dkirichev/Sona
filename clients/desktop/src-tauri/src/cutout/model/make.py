#!/usr/bin/env python3
"""Make subject.onnx.z from the published TRACER weights.

    make.py TRACER-Efficient-2.pth subject.onnx.z

The network is written out here layer by layer, for three reasons: the published code needs a
GPU to load, contains a Fourier transform our runtime would need an extra library for, and
cuts nothing it only needs in training. The weights keep their names. Every convolution's
weights are then rounded to 5 to 8 bits with one scale per output channel, the fewest where
there are the most of them, which changes the answer by less than a hundredth, and the file
is deflated.

Needs torch, numpy, onnx and onnxsim (made with 2.16.0, 2.5.5, 1.24.0 and 0.9.0).
"""
import hashlib
import math
import sys
import zlib

import numpy as np
import onnx
import onnxsim
import torch
import torch.nn as nn
import torch.nn.functional as F
from onnx import helper, numpy_helper

SHA256 = "21700c6d3ed5b189972cf557d1bcf5808ade90b957750b6c82f4d82aea76a9af"
SIDE = 352  # what this size of TRACER was trained at
# bits a weight, by how many weights a layer has at least; depthwise layers always get 8
BITS = [(60_000, 5), (20_000, 6), (5_000, 7), (0, 8)]

# EfficientNet-B2: repeats, kernel, stride, expansion, channels in and out of each stage
WIDTH, DEPTH, NOMINAL = 1.1, 1.2, 260
STAGES = [
    (1, 3, 1, 1, 32, 16),
    (2, 3, 2, 6, 16, 24),
    (2, 5, 2, 6, 24, 40),
    (3, 3, 2, 6, 40, 80),
    (3, 5, 1, 6, 80, 112),
    (4, 5, 2, 6, 112, 192),
    (1, 3, 1, 6, 192, 320),
]
TAPS, TAP_CHANNELS = (4, 7, 15, 22), (24, 48, 120, 352)


def widen(channels):
    channels *= WIDTH
    rounded = max(8, int(channels + 4) // 8 * 8)
    return int(rounded + 8 if rounded < 0.9 * channels else rounded)


class Same(nn.Conv2d):
    """'Same' padding as TensorFlow has it: uneven, and fixed by the size `at` which the
    backbone was made for, not by the size it is used at."""

    def __init__(self, i, o, k, stride=1, at=1, **kw):
        super().__init__(i, o, k, stride=stride, **kw)
        p = max((math.ceil(at / stride) - 1) * stride + k - at, 0)
        self.pad = [p // 2, p - p // 2] * 2

    def forward(self, x):
        return super().forward(F.pad(x, self.pad) if self.pad[1] else x)


class Block(nn.Module):
    def __init__(self, k, stride, expand, i, o, at):
        super().__init__()
        m = i * expand
        self.expand, self.skip = expand != 1, stride == 1 and i == o
        if self.expand:
            self._expand_conv = Same(i, m, 1, bias=False)
            self._bn0 = nn.BatchNorm2d(m, eps=1e-3)
        self._depthwise_conv = Same(m, m, k, stride=stride, at=at, groups=m, bias=False)
        self._bn1 = nn.BatchNorm2d(m, eps=1e-3)
        s = max(1, i // 4)
        self._se_reduce, self._se_expand = Same(m, s, 1), Same(s, m, 1)
        self._project_conv = Same(m, o, 1, bias=False)
        self._bn2 = nn.BatchNorm2d(o, eps=1e-3)

    def forward(self, x):
        y = F.silu(self._bn0(self._expand_conv(x))) if self.expand else x
        y = F.silu(self._bn1(self._depthwise_conv(y)))
        s = self._se_expand(F.silu(self._se_reduce(y.mean((2, 3), keepdim=True))))
        y = self._bn2(self._project_conv(torch.sigmoid(s) * y))
        return y + x if self.skip else y


class Conv(nn.Module):
    def __init__(self, i, o, k, padding=0, dilation=1):
        super().__init__()
        self.conv = nn.Conv2d(i, o, k, padding=padding, dilation=dilation, bias=False)
        self.bn = nn.BatchNorm2d(o)

    def forward(self, x):
        return F.selu(self.bn(self.conv(x)))


class Depthwise(nn.Module):
    def __init__(self, c, k, padding, dilation):
        super().__init__()
        self.DWConv = nn.Conv2d(c, c, k, padding=padding, dilation=dilation, groups=c, bias=False)
        self.bn = nn.BatchNorm2d(c)

    def forward(self, x):
        return F.selu(self.bn(self.DWConv(x)))


class Separable(nn.Module):
    def __init__(self, i, o):
        super().__init__()
        self.DWConv = nn.Conv2d(i, i, 3, padding=1, groups=i, bias=False)
        self.bn = nn.BatchNorm2d(i)
        self.PWConv = nn.Conv2d(i, o, 1, bias=False)
        self.bn2 = nn.BatchNorm2d(o)

    def forward(self, x):
        return F.selu(self.bn2(self.PWConv(F.selu(self.bn(self.DWConv(x))))))


class FourScales(nn.Module):
    """The four dilated branches both edge modules have, and their sum with the input."""

    def branches(self, c):
        for n, (k, p, d) in enumerate(((1, 0, 1), (3, 1, 1), (3, 3, 3), (3, 5, 5)), 1):
            setattr(self, f"DWConv{n}", nn.Sequential(Depthwise(c, k, p, d), Conv(c, c // 4, 1)))

    def together(self, x):
        return torch.cat([getattr(self, f"DWConv{n}")(x) for n in (1, 2, 3, 4)], 1) + x


class UnionAttention(nn.Module):
    def __init__(self, c, channels_only):
        super().__init__()
        one = lambda o: nn.Conv2d(c, o, 1, bias=False)
        self.c, self.channels_only = c, channels_only
        self.bn, self.norm = nn.BatchNorm2d(c), nn.Sequential(nn.BatchNorm2d(c))
        self.channel_q, self.channel_k, self.channel_v, self.fc = one(c), one(c), one(c), one(c)
        if not channels_only:
            self.spatial_q, self.spatial_k, self.spatial_v = one(1), one(1), one(1)

    def forward(self, x):
        n = self.norm(x.mean((2, 3), keepdim=True))
        q, k, v = (f(n).squeeze(-1) for f in (self.channel_q, self.channel_k, self.channel_v))
        mix = torch.softmax(q @ k.transpose(1, 2), -1) @ v
        weight = torch.sigmoid(self.fc(mix.unsqueeze(-1)))
        x = x * weight + x
        if self.channels_only:
            return x
        # The tenth of the channels with the least weight is dropped: torch.quantile(…, 0.1)
        # as what it is, a value between two neighbours in order.
        at = 0.1 * (self.c - 1)
        low = -torch.topk(-weight.flatten(1), int(at) + 2, dim=1).values
        edge = low[:, int(at) : int(at) + 1] * (1 - at % 1) + low[:, int(at) + 1 :] * (at % 1)
        x = self.bn(x) * (weight * (weight > edge[:, :, None, None]).float())
        q, k, v = (f(x).squeeze(1) for f in (self.spatial_q, self.spatial_k, self.spatial_v))
        return (torch.softmax(q @ k.transpose(1, 2), -1) @ v + v).unsqueeze(1)


class FrequencyEdge(FourScales):
    """Edges, from what a round low-pass filter in the Fourier domain leaves over."""

    def __init__(self, c, n, radius=16):
        super().__init__()
        self.UAM, self.DWSConv, self.conv = UnionAttention(c, True), Separable(c, c), Conv(c, 1, 1)
        self.branches(c)
        # Only frequencies inside the circle are needed, so the transform and its inverse are
        # products with small constant matrices.
        k = torch.arange(1 - radius, radius, dtype=torch.float64)
        turn = 2 * math.pi * torch.arange(n, dtype=torch.float64)[:, None] * k[None] / n
        self.cos, self.sin = torch.cos(turn).float(), torch.sin(turn).float()
        self.disc = ((k[:, None] ** 2 + k[None] ** 2) < radius**2).float() / n**2

    def high(self, x):
        c, s = self.cos, self.sin
        across_c, across_s = x @ c, x @ s
        re = (c.T @ across_c - s.T @ across_s) * self.disc
        im = -(c.T @ across_s + s.T @ across_c) * self.disc
        return (x - (c @ (re @ c.T - im @ s.T) - s @ (re @ s.T + im @ c.T))).abs()

    def forward(self, x):
        return x + torch.relu(self.conv(self.together(self.DWSConv(self.UAM(self.high(x))))))


class ReceptiveField(nn.Module):
    def __init__(self, i, o):
        super().__init__()
        self.branch0 = nn.Sequential(Conv(i, o, 1))
        for n, k in ((1, 3), (2, 5), (3, 7)):
            branch = nn.Sequential(
                Conv(i, o, 1), Conv(o, o, (1, k), (0, k // 2)), Conv(o, o, (k, 1), (k // 2, 0)), Conv(o, o, 3, k, k)
            )
            setattr(self, f"branch{n}", branch)
        self.conv_cat, self.conv_res = Conv(4 * o, o, 3, 1), Conv(i, o, 1)

    def forward(self, x):
        all_four = torch.cat([self.branch0(x), self.branch1(x), self.branch2(x), self.branch3(x)], 1)
        return torch.relu(self.conv_cat(all_four) + self.conv_res(x))


class Aggregation(nn.Module):
    def __init__(self, a=32, b=64, c=128):
        super().__init__()
        self.conv_upsample1, self.conv_upsample2 = Conv(c, b, 3, 1), Conv(c, a, 3, 1)
        self.conv_upsample3, self.conv_upsample4 = Conv(b, a, 3, 1), Conv(c, c, 3, 1)
        self.conv_upsample5, self.conv_concat2 = Conv(b + c, b + c, 3, 1), Conv(b + c, b + c, 3, 1)
        self.conv_concat3 = Conv(a + b + c, a + b + c, 3, 1)
        self.UAM = UnionAttention(a + b + c, False)

    def forward(self, e4, e3, e2):
        up = lambda x: F.interpolate(x, scale_factor=2, mode="bilinear", align_corners=True)
        u4 = up(e4)
        m3 = self.conv_upsample1(u4) * e3
        m2 = self.conv_upsample2(up(u4)) * self.conv_upsample3(up(e3)) * e2
        m3 = self.conv_concat2(torch.cat([m3, self.conv_upsample4(u4)], 1))
        return self.UAM(self.conv_concat3(torch.cat([m2, self.conv_upsample5(up(m3))], 1)))


class ObjectAttention(FourScales):
    def __init__(self, c):
        super().__init__()
        self.DWSConv, self.conv1 = Separable(c, c // 2), Conv(c // 2, 1, 1)
        self.branches(c // 2)

    def forward(self, decoded, encoded):
        inside = torch.sigmoid(decoded)
        rest = 1 - inside
        x = inside * encoded + rest * (rest <= 0.93).float() * encoded
        return torch.relu(self.conv1(self.together(self.DWSConv(x)))) + decoded


class Backbone(nn.Module):
    def __init__(self):
        super().__init__()
        self._conv_stem = Same(3, widen(32), 3, stride=2, at=NOMINAL, bias=False)
        self._bn0 = nn.BatchNorm2d(widen(32), eps=1e-3)
        self._blocks, at = nn.ModuleList(), math.ceil(NOMINAL / 2)
        for repeats, k, stride, expand, i, o in STAGES:
            i, o = widen(i), widen(o)
            for n in range(math.ceil(repeats * DEPTH)):
                self._blocks.append(Block(k, stride if n == 0 else 1, expand, i if n == 0 else o, o, at))
                at = math.ceil(at / stride) if n == 0 else at
        self.Frequency_Edge_Module1 = FrequencyEdge(TAP_CHANNELS[0], SIDE // 4)

    def forward(self, x):
        x, taps = F.silu(self._bn0(self._conv_stem(x))), []
        for n, block in enumerate(self._blocks):
            x = block(x)
            if n == TAPS[0]:
                x = self.Frequency_Edge_Module1(x)
            if n in TAPS:
                taps.append(x)
        return taps


class Tracer(nn.Module):
    def __init__(self):
        super().__init__()
        self.model, self.agg = Backbone(), Aggregation()
        self.rfb2 = ReceptiveField(TAP_CHANNELS[1], 32)
        self.rfb3 = ReceptiveField(TAP_CHANNELS[2], 64)
        self.rfb4 = ReceptiveField(TAP_CHANNELS[3], 128)
        self.ObjectAttention2 = ObjectAttention(TAP_CHANNELS[1])
        self.ObjectAttention1 = ObjectAttention(TAP_CHANNELS[0])

    def forward(self, x):
        up = lambda t, k: F.interpolate(t, scale_factor=k, mode="bilinear", align_corners=False)
        f = self.model(x)
        d0 = self.agg(self.rfb4(f[3]), self.rfb3(f[2]), self.rfb2(f[1]))
        d1 = self.ObjectAttention2(d0, f[1])
        d2 = self.ObjectAttention1(up(d1, 2), f[0])
        return torch.sigmoid((up(d2, 4) + up(d1, 8) + up(d0, 8)) / 3)


def without_selu(graph):
    """SELU is ELU times a constant, and the runtime has ELU."""
    graph.initializer.append(numpy_helper.from_array(np.float32(1.0507009873554805), "selu_scale"))
    nodes = []
    for n in graph.node:
        if n.op_type != "Selu":
            nodes.append(n)
            continue
        elu = n.output[0] + "_elu"
        nodes.append(helper.make_node("Elu", n.input, [elu], alpha=1.6732632423543772, name=elu))
        nodes.append(helper.make_node("Mul", [elu, "selu_scale"], n.output, name=n.name))
    del graph.node[:]
    graph.node.extend(nodes)
    del graph.value_info[:]


def scales(w, steps):
    """One scale per row, with the least squared error after rounding to ±steps."""
    top, best = np.abs(w).max(1, keepdims=True) + 1e-12, None
    for cut in np.linspace(1.0, 0.45, 23):
        s = top * cut / steps
        error = ((np.clip(np.round(w / s), -steps, steps) * s - w) ** 2).sum(1, keepdims=True)
        if best is None:
            best = error, s
        else:
            less = error < best[0]
            best = np.where(less, error, best[0]), np.where(less, s, best[1])
    return best[1]


def quantize(graph):
    uses = {}
    for n in graph.node:
        for i, name in enumerate(n.input):
            uses.setdefault(name, []).append((n, i))
    kept, unpack = [], []
    for t in graph.initializer:
        w, use = numpy_helper.to_array(t), uses.get(t.name, [])
        if w.size < 256 or [(n.op_type, i) for n, i in use] != [("Conv", 1)]:
            kept.append(t)
            continue
        groups = next((a.i for a in use[0][0].attribute if a.name == "group"), 1)
        bits = 8 if groups > 1 else next(b for least, b in BITS if w.size >= least)
        steps = 2 ** (bits - 1) - 1
        rows = w.reshape(w.shape[0], -1)
        s = scales(rows, steps)
        q = np.clip(np.round(rows / s), -steps, steps).astype(np.int8).reshape(w.shape)
        kept.append(numpy_helper.from_array(q, t.name + "_q"))
        kept.append(numpy_helper.from_array(s[:, 0].astype(np.float32), t.name + "_s"))
        names = [t.name + "_q", t.name + "_s"]
        unpack.append(helper.make_node("DequantizeLinear", names, [t.name], axis=0, name=t.name + "_dq"))
    nodes = unpack + list(graph.node)
    del graph.initializer[:], graph.node[:]
    graph.initializer.extend(kept)
    graph.node.extend(nodes)


def main(source, target):
    with open(source, "rb") as f:
        if hashlib.sha256(f.read()).hexdigest() != SHA256:
            sys.exit(f"{source} is not the published file")
    weights = torch.load(source, map_location="cpu", weights_only=True)
    net = Tracer()
    net.load_state_dict({k.removeprefix("module."): v for k, v in weights.items()})
    net.eval()
    with torch.no_grad():
        torch.onnx.export(
            net, torch.zeros(1, 3, SIDE, SIDE), target, opset_version=17,
            input_names=["picture"], output_names=["subject"], dynamo=False,
        )
    model, ok = onnxsim.simplify(onnx.load(target))
    if not ok:
        sys.exit("simplifying changed the network")
    without_selu(model.graph)
    quantize(model.graph)
    onnx.checker.check_model(model)
    data = zlib.compress(model.SerializeToString(deterministic=True), 9)
    with open(target, "wb") as f:
        f.write(data)
    print(f"{target}: {len(data)} bytes, sha256 {hashlib.sha256(data).hexdigest()}")


if __name__ == "__main__":
    main(*sys.argv[1:])
