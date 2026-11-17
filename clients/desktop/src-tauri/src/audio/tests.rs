use super::*;

/// The regression guard for the two-day screen-share echo bug.
///
/// `BufferSize::Default` on the PulseAudio host means "server, you decide", and the
/// server decides in seconds — 2.012 s, measured. Anything that searches for an echo,
/// or simply expects a call to be answerable in real time, is dead at that latency.
/// If this test ever fails because the line was tidied away, read
/// [`host_config`] before changing it back.
#[cfg(not(target_os = "android"))]
#[test]
fn the_pulse_host_is_never_left_to_pick_its_own_buffer_size() {
    let base = cpal::StreamConfig {
        channels: 2,
        sample_rate: SAMPLE_RATE,
        buffer_size: cpal::BufferSize::Default,
    };
    #[cfg(target_os = "linux")]
    {
        let pulse = host_config(base.clone(), cpal::HostId::PulseAudio);
        assert_eq!(
            pulse.buffer_size,
            cpal::BufferSize::Fixed(SAMPLES_PER_FRAME as u32),
            "the Pulse host was left to choose its own buffer size, which is how the \
             screen-share echo ended up 2.012 s away from a 512 ms search"
        );
        // The low-latency host is deliberately untouched.
        let alsa = host_config(base.clone(), cpal::HostId::Alsa);
        assert_eq!(alsa.buffer_size, cpal::BufferSize::Default);
    }
    // Rate and channel count must survive either way.
    let out = host_config(base, cpal::default_host().id());
    assert_eq!((out.channels, out.sample_rate), (2, SAMPLE_RATE));
}

#[test]
fn ring_drops_the_oldest_frame_not_the_newest() {
    let ring = FrameRing::<u8>::new(3, &probe::CAP_PUSH, &probe::CAP_DROP);
    for i in 0..5u8 {
        ring.push(i);
    }
    assert_eq!(ring.len(), 3);
    // 0 and 1 were evicted; the freshest audio survives.
    assert_eq!(ring.pop(), Some(2));
    assert_eq!(ring.pop(), Some(3));
    assert_eq!(ring.pop(), Some(4));
    assert_eq!(ring.pop(), None);
}

/// Real devices, real streams: `cargo test -- --ignored duplex_smoke` on a machine
/// with a microphone. Ignored by default (CI runners have no audio hardware), but
/// it is the check that would have caught the silent Linux call — the failure was a
/// device sample format (`I32`, what the PulseAudio host reports on PipeWire) that
/// no stream was ever built for, so capture never produced a single frame.
#[test]
#[ignore]
fn duplex_smoke() {
    let (mut audio, _aux) = start().expect("audio devices");
    std::thread::sleep(std::time::Duration::from_millis(600));
    let mut frame = [0i16; SAMPLES_PER_FRAME];
    let mut got = 0;
    for _ in 0..CAPTURE_RING_FRAMES {
        if audio.read_frame(&mut frame) {
            got += 1;
        }
    }
    assert!(got > 0, "no capture frames in 600 ms");
    // Playout accepts frames and reports its depth (drives concealment).
    audio.write_frame(&frame);
    assert!(audio.playout_queued().is_some());
}
