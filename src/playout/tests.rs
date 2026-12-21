use super::*;

fn pcm(samples: &[i16]) -> Vec<f32> {
    samples.iter().map(|s| f32::from(*s) / 32768.).collect()
}

fn timing(rtp: u32) -> Timing {
    Timing {
        reference_ns: 0,
        until_ns: 10_000_000_000,
        rtp: rtp.into(),
        clock_rate: 1.0,
    }
}

#[test]
fn resamples_44100_to_48000_across_rtp_wrap() {
    let (mut writer, mut renderer) = playout(44_100, 1, 48_000);
    assert!(writer.push(u32::MAX, &pcm(&[0, 100, 200, 300])).unwrap());
    writer.schedule(Some(timing(u32::MAX)), true);
    let mut output = [0f32; 4];
    let block = renderer.render(&mut output, 1, 0);
    for (i, s) in output.into_iter().enumerate() {
        assert!((s * 32768. - i as f32 * 91.875).abs() < 0.001);
    }
    assert_eq!((block.rendered, block.missing), (4, 0));
}

#[test]
fn continuous_stereo_waveform_survives_a_clock_handoff_across_rtp_wrap() {
    let origin = u32::MAX - 22_049;
    let signal: Vec<i16> = (0..44_101)
        .flat_map(|i| {
            let phase = i as f64 * 997.0 * std::f64::consts::TAU / 44_100.0;
            [
                (phase.sin() * 12_000.0) as i16,
                (phase.cos() * 12_000.0) as i16,
            ]
        })
        .collect();
    let packet = pcm(&signal);
    for phase_offset in [0, 8] {
        let (mut writer, mut output) = playout(44_100, 2, 48_000);
        let (mut reference_writer, mut reference) = playout(44_100, 2, 48_000);
        for stream in [&mut writer, &mut reference_writer] {
            assert!(stream.push(origin, &packet).unwrap());
            stream.schedule(Some(timing(origin)), true);
        }
        for block in 0..100 {
            let dac_ns = block * 10_000_000;
            if block == 50 {
                writer.schedule(
                    Some(Timing {
                        reference_ns: dac_ns,
                        ..timing(origin.wrapping_add(22_050 + phase_offset))
                    }),
                    false,
                );
            }
            let mut actual = [0i16; 960];
            let mut expected = [0i16; 960];
            let result = output.render(&mut actual, 2, dac_ns);
            reference.render(&mut expected, 2, dac_ns);
            assert_eq!((result.rendered, result.missing), (480, 0));
            if phase_offset == 0 || block < 50 {
                assert_eq!(actual, expected);
            } else if block == 50 {
                // Even with a phase adjustment, the first stereo pair continues
                // from the exact next sample instead of jumping eight samples.
                assert_eq!(actual[..2], expected[..2]);
            }
        }
    }
}

#[test]
fn stereo_uses_front_channels_and_downmixes_for_mono() {
    let (mut writer, mut renderer) = playout(48_000, 2, 48_000);
    writer
        .push(0, &pcm(&[32_000, -16_000, 12_000, 28_000]))
        .unwrap();
    writer.schedule(Some(timing(0)), true);
    let mut surround = [9f32; 6];
    renderer.render(&mut surround, 6, 0);
    assert_eq!(
        surround,
        [
            32_000.0 / 32_768.0,
            -16_000.0 / 32_768.0,
            0.0,
            0.0,
            0.0,
            0.0
        ]
    );
    let mut mono = [0i16; 1];
    renderer.render(&mut mono, 1, 20_833);
    assert_eq!(mono, [20_000]);
}

#[test]
fn full_queue_leaves_the_entire_packet_for_retry() {
    let (mut writer, mut renderer) = playout(2, 1, 2);
    assert!(writer.push(0, &pcm(&[1, 2, 3, 4, 5])).unwrap());
    let tail = pcm(&[6, 7]);
    assert!(!writer.push(5, &tail).unwrap());
    writer.schedule(Some(timing(0)), true);
    let mut first = [0i16; 2];
    renderer.render(&mut first, 1, 0);
    assert_eq!(first, [1, 2]);
    assert!(writer.push(5, &tail).unwrap());
    let mut rest = [0i16; 5];
    renderer.render(&mut rest, 1, 1_000_000_000);
    assert_eq!(rest, [3, 4, 5, 6, 7]);
    assert!(writer.push(7, &[0.; 7]).is_err());
}

#[test]
fn flush_drops_old_pcm_and_keeps_packets_written_before_the_next_callback() {
    let (mut writer, mut renderer) = playout(1000, 1, 1000);
    writer.push(21, &pcm(&[1, 2, 3])).unwrap();
    writer.schedule(Some(timing(21)), true);
    renderer.render(&mut [0i16; 1], 1, 0);
    writer.flush();
    writer.push(21, &pcm(&[9, 8, 7])).unwrap();
    writer.schedule(Some(timing(21)), false);
    let mut output = [0i16; 3];
    let block = renderer.render(&mut output, 1, 0);
    assert_eq!(output, [9, 8, 7]);
    assert_eq!(block.missing, 0);
}

#[test]
fn underrun_is_silent_at_the_gap_and_recovers_at_the_original_timestamp() {
    let (mut writer, mut renderer) = playout(1000, 1, 1000);
    writer.push(10, &pcm(&[1, 2])).unwrap();
    writer.push(14, &pcm(&[5, 6])).unwrap();
    writer.schedule(Some(timing(10)), true);
    let mut output = [9i16; 6];
    let block = renderer.render(&mut output, 1, 0);
    assert_eq!(output, [1, 2, 0, 0, 5, 6]);
    assert_eq!((block.rendered, block.missing, block.signal), (4, 2, true));
}

#[test]
fn starts_on_the_first_valid_frame_inside_the_hardware_block() {
    let (mut writer, mut renderer) = playout(1000, 1, 1000);
    writer.push(0, &pcm(&[10, 20, 30, 40])).unwrap();
    writer.schedule(
        Some(Timing {
            reference_ns: 1_500_000,
            ..timing(0)
        }),
        true,
    );
    let mut output = [1i16; 4];
    let block = renderer.render(&mut output, 1, 0);
    assert_eq!(output, [0, 0, 15, 25]);
    assert_eq!((block.rendered, block.missing), (2, 0));
}

#[test]
fn clock_expiry_mutes_inside_a_block_and_reacquisition_resets_phase() {
    let (mut writer, mut renderer) = playout(1000, 1, 1000);
    writer.push(10, &pcm(&[1, 2, 3, 4, 5])).unwrap();
    writer.schedule(
        Some(Timing {
            until_ns: 2_000_000,
            ..timing(10)
        }),
        true,
    );
    let mut output = [9i16; 4];
    renderer.render(&mut output, 1, 0);
    assert_eq!(output, [1, 2, 0, 0]);
    let mut muted = [0u16; 4];
    let block = renderer.render(&mut muted, 1, 2_000_000);
    assert_eq!(muted, [32768; 4]);
    assert_eq!((block.rendered, block.missing), (0, 0));
    writer.schedule(Some(timing(14)), false);
    renderer.render(&mut output[..1], 1, 0);
    assert_eq!(output[0], 5);
}

#[test]
fn clock_outage_keeps_the_next_audible_frame_ready_in_a_full_queue() {
    let (mut writer, mut renderer) = playout(1000, 1, 1000);
    let origin = u32::MAX - 1000;
    writer.push(origin, &pcm(&[1; 3000])).unwrap();
    writer.schedule(Some(timing(origin)), true);
    renderer.render(&mut [0i16; 1], 1, 0);
    writer.mute(true);
    let mut silent = [9i16; 1];
    renderer.render(&mut silent, 1, 3_000_000_000);
    assert_eq!(silent, [0]);
    assert!(
        writer
            .push(origin.wrapping_add(3000), &pcm(&[8; 1000]))
            .unwrap()
    );
    writer.schedule(Some(timing(origin)), true);
    let mut resumed = [0i16; 1];
    let block = renderer.render(&mut resumed, 1, 3_500_000_000);
    assert_eq!(resumed, [8]);
    assert_eq!(block.missing, 0);
}

#[test]
fn paused_and_long_expired_clocks_preserve_queued_audio() {
    for (same_timeline, time) in [(false, 3_000_000_000), (true, 31_000_000_000)] {
        let (mut writer, mut renderer) = playout(1000, 1, 1000);
        writer.push(0, &pcm(&[7; 3000])).unwrap();
        writer.schedule(Some(timing(0)), true);
        writer.mute(same_timeline);
        renderer.render(&mut [9i16; 1], 1, time);
        assert!(!writer.push(3000, &pcm(&[8])).unwrap());
        writer.schedule(Some(timing(0)), true);
        let mut output = [0i16; 1];
        renderer.render(&mut output, 1, 0);
        assert_eq!(output, [7]);
    }
}

#[test]
fn callback_jitter_and_device_drift_never_jump_the_pcm_phase() {
    let source = 44_100.0;
    let device = 48_000.0;
    let mut cursor = Cursor::default();
    let origin = RTP_CYCLE - 100.0;
    let mut next = origin;
    for i in 0..30_000 {
        let true_position = origin + f64::from(i) * 441.0 * 1.00015;
        let jitter = if i == 0 {
            0.0
        } else if i % 2 == 0 {
            -220.0
        } else {
            220.0
        };
        let (position, step) = cursor.block(true_position + jitter, 1.0, source, device, 480);
        assert_eq!(position, next);
        assert!((step - source / device).abs() < 0.002);
        next = (position + 480.0 * step).rem_euclid(RTP_CYCLE);
    }
    let ideal = (origin + 30_000.0 * 441.0 * 1.00015).rem_euclid(RTP_CYCLE);
    assert!(
        (next - ideal).abs() < source * 0.001,
        "more than 1 ms of drift"
    );
}

#[test]
#[ignore = "local release-mode timing measurement"]
fn time_stereo_pcm_queue_and_renderer() {
    use std::{hint::black_box, time::Instant};

    let (mut writer, mut renderer) = playout(44_100, 2, 48_000);
    let packet = pcm(&(0..882).map(|i| i as i16 * 20 - 8000).collect::<Vec<_>>());
    writer.push(0, &pcm(&[100, -100])).unwrap();
    let blocks = 6000;
    writer.schedule(
        Some(Timing {
            until_ns: 60_000_000_000,
            ..timing(0)
        }),
        true,
    );
    let mut output = [0f32; 960];
    let mut missing = 0;
    let start = Instant::now();
    for i in 0..blocks {
        assert!(writer.push(1 + i * 441, black_box(&packet)).unwrap());
        missing += renderer
            .render(&mut output, 2, u64::from(i) * 10_000_000)
            .missing;
        black_box(&output);
    }
    let elapsed = start.elapsed();
    assert_eq!(missing, 0);
    println!(
        "60 s of stereo PCM in {elapsed:?} ({:?} per 10 ms block)",
        elapsed / blocks
    );
}

#[test]
fn stereo_float_packet_is_saturated_and_published_atomically() {
    let (mut writer, mut renderer) = playout(8000, 2, 8000);
    assert!(writer.push(0, &[1f32]).is_err());
    assert!(writer.push(0, &[0.5f32, -0.25, 1.25, -1.5]).unwrap());
    writer.schedule(Some(timing(0)), true);
    let mut output = [0i16; 4];
    assert_eq!(renderer.render(&mut output, 2, 0).rendered, 2);
    assert_eq!(output, [16384, -8192, i16::MAX, i16::MIN]);
}

#[test]
fn band_limited_conversion_preserves_high_notes_and_rejects_aliasing() {
    for (rate, hz, pass) in [(44_100, 15_000., true), (96_000, 32_000., false)] {
        let tone = |i: usize, fs: u32| {
            (0.7 * (std::f64::consts::TAU * hz * i as f64 / f64::from(fs)).sin()) as f32
        };
        let (mut tx, mut rx) = playout(rate, 1, 48_000);
        let input: Vec<_> = (0..(rate / 10) as usize).map(|i| tone(i, rate)).collect();
        let origin = u32::MAX - 2179;
        tx.push(origin, &input).unwrap();
        tx.schedule(Some(timing(origin)), true);
        let mut out = [0f32; 4700];
        assert_eq!(rx.render(&mut out, 1, 0).missing, 0);
        let mut squared = 0.;
        for (i, &actual) in out.iter().enumerate().skip(64) {
            let ideal = if pass { tone(i, 48_000) } else { 0. };
            squared += (actual - ideal).powi(2);
        }
        let rms = (squared / (out.len() - 64) as f32).sqrt();
        assert!(
            rms < 0.001,
            "{rate} Hz source, {hz} Hz tone, rms error {rms}"
        );
    }
}

#[test]
fn float_output_preserves_quiet_samples_and_silences_non_finite_input() {
    let (mut tx, mut rx) = playout(48_000, 2, 48_000);
    tx.push(0, &[1e-7, -1e-7, f32::NAN, f32::INFINITY]).unwrap();
    tx.schedule(Some(timing(0)), true);
    let mut output = [0f32; 4];
    rx.render(&mut output, 2, 0);
    assert_eq!(output, [1e-7, -1e-7, 0., 0.]);
}

#[test]
fn simulated_output_clocks_stay_within_two_ms_over_thirty_hours() {
    // Simulate 50 ms callbacks at two DACs with opposite 150 ppm errors.
    // The sender clock wraps even when it starts at zero.
    let mut cursors = [Cursor::default(), Cursor::default()];
    let mut peak = 0.0f64;
    for i in 0..30 * 3600 * 20 {
        let mut error = [0.; 2];
        for (n, (rate, drift)) in [(44_100., 1.00015), (48_000., 0.99985)]
            .into_iter()
            .enumerate()
        {
            let ideal = f64::from(i) * 2205. * drift;
            let jitter = match (i + n as i32) % 4 {
                1 if i > 0 => 22.,
                3 => -22.,
                _ => 0.,
            };
            let (phase, _) = cursors[n].block(
                (ideal + jitter).rem_euclid(RTP_CYCLE),
                1.,
                44_100.,
                rate,
                (rate / 20.) as usize,
            );
            error[n] = (phase - ideal + RTP_CYCLE / 2.).rem_euclid(RTP_CYCLE) - RTP_CYCLE / 2.;
        }
        peak = peak.max((error[0] - error[1]).abs() / 44_100.);
    }
    assert!(peak < 0.002, "peak separation {} ms", peak * 1000.);
}
