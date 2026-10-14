use super::*;

fn fmt(channels: u32, format: SampleFormat) -> AudioFormat {
    AudioFormat {
        sample_rate: 48_000,
        channels,
        format,
    }
}

#[test]
fn stub_name_is_auhal() {
    assert_eq!(AuhalBackend::new().name(), "auhal");
    assert_eq!(auhal_backend().name(), "auhal");
}

#[test]
fn stub_is_unavailable_with_reason() {
    // On this host the live device is never available; on a live Mac
    // build this flips with the feature (box-gated).
    #[cfg(not(all(target_os = "macos", feature = "auhal-output")))]
    {
        assert!(!is_available());
        assert!(!unavailable_reason().is_empty());
        assert!(!probe_has_output());
    }
}

#[test]
fn stub_init_fails_honestly() {
    #[cfg(not(all(target_os = "macos", feature = "auhal-output")))]
    {
        let mut b = AuhalBackend::new();
        let err = b.init(fmt(2, SampleFormat::S16)).unwrap_err();
        assert!(
            matches!(err, AudioError::Init(_)),
            "init must fail as Init, got {err:?}"
        );
        assert!(
            err.to_string().contains("unavailable"),
            "diagnostic must say unavailable, got {err}"
        );
    }
}

#[test]
fn stub_write_fails_without_device() {
    #[cfg(not(all(target_os = "macos", feature = "auhal-output")))]
    {
        let mut b = AuhalBackend::new();
        let frame = AudioFrame {
            pts_us: 0,
            sample_rate: 48_000,
            channels: 2,
            sample_fmt: SampleFormat::S16.av_value(),
            nb_samples: 1024,
            data: vec![0u8; 4096],
            frame_number: 0,
        };
        let err = b.write(&frame).unwrap_err();
        assert!(matches!(err, AudioError::Write(_)));
    }
}

#[test]
fn stub_pause_fails_without_device() {
    #[cfg(not(all(target_os = "macos", feature = "auhal-output")))]
    {
        let mut b = AuhalBackend::new();
        assert!(matches!(
            b.set_pause(true).unwrap_err(),
            AudioError::Control(_)
        ));
    }
}

#[test]
fn stub_state_is_idle_zeros_and_reset_is_safe() {
    let mut b = AuhalBackend::default();
    b.start();
    b.reset();
    b.uninit();
    let st = b.get_state();
    assert!(!st.playing);
    assert_eq!(st.delay_seconds, 0.0);
    assert_eq!(st.free_samples, 0);
    assert_eq!(st.queued_samples, 0);
}

#[test]
fn stub_lists_no_devices_without_sdk() {
    #[cfg(not(all(target_os = "macos", feature = "auhal-output")))]
    assert!(AuhalBackend::new().list_devs().is_empty());
}

#[test]
fn channel_negotiation_follows_stereo_rule() {
    assert_eq!(negotiate_channels(6, 2), 2);
    assert_eq!(negotiate_channels(2, 2), 2);
    assert_eq!(negotiate_channels(1, 1), 2);
    assert_eq!(negotiate_channels(6, 0), 2);
    assert_eq!(negotiate_channels(0, 8), 2);
    assert_eq!(negotiate_channels(6, 8), 6);
    assert_eq!(negotiate_channels(8, 6), 6);
}

#[test]
fn format_negotiation_keeps_rate_and_deplanarizes() {
    let adopted = negotiate_format(
        AudioFormat {
            sample_rate: 44_100,
            channels: 6,
            format: SampleFormat::FloatPlanar,
        },
        8,
    );
    assert_eq!(adopted.sample_rate, 44_100);
    assert_eq!(adopted.channels, 6);
    assert_eq!(adopted.format, SampleFormat::Float);

    let stereo = negotiate_format(fmt(6, SampleFormat::S16), 2);
    assert_eq!(stereo.channels, 2);
    assert_eq!(stereo.format, SampleFormat::S16);

    let packed = negotiate_format(fmt(2, SampleFormat::S16), 8);
    assert_eq!(packed, fmt(2, SampleFormat::S16));
}

#[test]
fn asbd_params_describe_packed_lpcm() {
    let p = asbd_params(fmt(2, SampleFormat::S16));
    assert_eq!(p.sample_rate, 48_000.0);
    assert_eq!(p.format_id, K_AUDIO_FORMAT_LINEAR_PCM);
    assert_eq!(
        p.format_flags,
        K_AUDIO_FORMAT_FLAG_IS_SIGNED | K_AUDIO_FORMAT_FLAG_IS_PACKED
    );
    assert_eq!(p.frames_per_packet, 1);
    assert_eq!(p.bytes_per_frame, 4);
    assert_eq!(p.bytes_per_packet, 4);
    assert_eq!(p.channels_per_frame, 2);
    assert_eq!(p.bits_per_channel, 16);

    let f = asbd_params(fmt(2, SampleFormat::Float));
    assert_eq!(
        f.format_flags,
        K_AUDIO_FORMAT_FLAG_IS_FLOAT | K_AUDIO_FORMAT_FLAG_IS_PACKED
    );
    assert_eq!(f.bits_per_channel, 32);

    let u = asbd_params(fmt(1, SampleFormat::U8));
    assert_eq!(u.format_flags, K_AUDIO_FORMAT_FLAG_IS_PACKED);
    assert_eq!(u.bytes_per_frame, 1);
}

#[test]
fn sample_codec_roundtrips_within_one_lsb() {
    // S16 full-scale pair through the bridge.
    let (hi, lh) = encode_sample_f32(32767.0 / 32768.0, SampleFormat::S16);
    assert_eq!(lh, 2);
    assert_eq!(i16::from_ne_bytes([hi[0], hi[1]]), 32767);
    let (lo, _) = encode_sample_f32(-1.0, SampleFormat::S16);
    assert_eq!(i16::from_ne_bytes([lo[0], lo[1]]), -32768);
    // Silence encodes to container zero (U8 centers at 128, not 0).
    let (z, lz) = encode_sample_f32(0.0, SampleFormat::Float);
    assert_eq!(lz, 4);
    assert_eq!(f32::from_ne_bytes([z[0], z[1], z[2], z[3]]), 0.0);
    let (zu, _) = encode_sample_f32(0.0, SampleFormat::U8);
    assert_eq!(zu[0], 128);
}

#[test]
fn staging_serves_callback_bytes_with_silence_pad() {
    let mut st = AuhalStaging::new(fmt(2, SampleFormat::Float));
    let frame = AudioFrame {
        pts_us: 0,
        sample_rate: 48_000,
        channels: 2,
        sample_fmt: SampleFormat::S16.av_value(),
        nb_samples: 256,
        data: vec![0u8; 256 * 2 * 2],
        frame_number: 0,
    };
    st.push_frame(&frame).unwrap();
    assert_eq!(st.queued_frames(), 256);
    // Exact service: 256 frames × 2ch × 4B.
    let (bytes, start) = st.take_callback_bytes(256);
    assert_eq!((bytes.len(), start), (256 * 2 * 4, Some(0)));
    assert_eq!(st.queued_frames(), 0);
    // Empty store serves padded silence with no PTS.
    let (pad, start) = st.take_callback_bytes(128);
    assert_eq!(pad.len(), 128 * 2 * 4);
    assert!(pad.iter().all(|b| *b == 0));
    assert_eq!(start, None);
    // Foreign rates are a re-init signal, not silent resampling.
    let bad = AudioFrame {
        pts_us: 0,
        sample_rate: 44_100,
        channels: 2,
        sample_fmt: SampleFormat::S16.av_value(),
        nb_samples: 256,
        data: vec![0u8; 256 * 2 * 2],
        frame_number: 0,
    };
    assert!(matches!(st.push_frame(&bad), Err(AudioError::Write(_))));
    st.clear();
}

#[test]
fn pull_feed_serves_fifo_and_tracks_queue() {
    let mut feed = PullFeed::new();
    assert!(feed.is_empty());
    feed.stage(0, 1024);
    feed.stage(21_333, 512);
    assert_eq!(feed.queued_samples(), 1536);

    let (served, start) = feed.take_frames(1024);
    assert_eq!((served, start), (1024, Some(0)));
    assert_eq!(feed.queued_samples(), 512);

    // Partial head keeps its remainder with an advanced PTS.
    feed.stage(32_000, 1024);
    let (served, start) = feed.take_frames(1024);
    assert_eq!(served, 1024);
    assert_eq!(start, Some(21_333));
    assert_eq!(feed.queued_samples(), 512);
}

#[test]
fn pull_feed_underrun_serves_short_and_clears_on_seek() {
    let mut feed = PullFeed::new();
    feed.stage(0, 256);
    let (served, start) = feed.take_frames(1024);
    assert_eq!((served, start), (256, Some(0)));
    assert!(feed.is_empty());

    // Empty feed: nothing served, no PTS.
    assert_eq!(feed.take_frames(512), (0, None));

    feed.stage(0, 512);
    feed.clear();
    assert!(feed.is_empty());
    assert_eq!(feed.queued_samples(), 0);
}

#[test]
fn quantum_end_pts_math() {
    assert_eq!(quantum_end_pts_us(1_000_000, 48_000, 48_000), 2_000_000);
    assert_eq!(quantum_end_pts_us(0, 1024, 48_000), 21_333);
    assert_eq!(quantum_end_pts_us(5, 0, 48_000), 5);
    assert_eq!(quantum_end_pts_us(5, 1024, 0), 5);
}

#[test]
fn delay_math_sums_queue_and_hardware() {
    assert_eq!(delay_seconds(48_000, 0, 48_000), 1.0);
    assert_eq!(delay_seconds(0, 512, 48_000), 512.0 / 48_000.0);
    assert_eq!(delay_seconds(1024, 512, 0), 0.0);
}

#[test]
fn callback_latency_clamps_past_stamps_at_zero() {
    assert_eq!(callback_latency_ticks(200, 100), 100);
    assert_eq!(callback_latency_ticks(100, 200), 0);
    assert_eq!(callback_latency_ticks(100, 100), 0);
}

#[test]
fn backend_is_send() {
    fn assert_send<T: Send>() {}
    assert_send::<AuhalBackend>();
}

#[test]
fn output_component_selects_hal_only_for_explicit_ids() {
    // The mpv subtype switch (ao_coreaudio.c:290-292).
    assert_eq!(output_component(None), OutputComponent::DefaultOutput);
    assert_eq!(output_component(Some("")), OutputComponent::DefaultOutput);
    assert_eq!(output_component(Some("57")), OutputComponent::HalOutput);
    assert_eq!(
        output_component(Some("Built-in Output")),
        OutputComponent::HalOutput
    );
}

#[test]
fn parse_device_id_roundtrips_list_ids() {
    // Enumerated ids are numeric strings; everything else keeps the
    // default route (or a name match on a Mac box).
    assert_eq!(parse_device_id("57"), Some(57));
    assert_eq!(parse_device_id("0"), Some(0));
    assert_eq!(parse_device_id("4294967295"), Some(u32::MAX));
    assert_eq!(parse_device_id(""), None);
    assert_eq!(parse_device_id("default"), None);
    assert_eq!(parse_device_id("Built-in Output"), None);
}

#[test]
fn explicit_device_defaults_to_default_route() {
    let mut b = AuhalBackend::new();
    assert_eq!(b.explicit_device_id(), None);
    assert_eq!(
        output_component(b.explicit_device_id()),
        OutputComponent::DefaultOutput
    );
    b.set_explicit_device_id(Some("57".to_owned()));
    assert_eq!(b.explicit_device_id(), Some("57"));
    assert_eq!(
        output_component(b.explicit_device_id()),
        OutputComponent::HalOutput
    );
    // Clearing restores the default route; neither state affects the
    // headless contract (covered headlessly below in the stub build).
    b.set_explicit_device_id(None);
    assert_eq!(b.explicit_device_id(), None);
}
