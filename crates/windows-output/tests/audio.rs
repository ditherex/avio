#![cfg(windows)]

use std::thread;
use std::time::{Duration, Instant};

use playback_core::{AudioFormat, AudioSink};
use windows_output::{AudioOutput, default_audio_endpoint_available};

#[test]
fn wasapi_device_clock_pauses_flushes_and_drains() {
    if !default_audio_endpoint_available().unwrap() {
        assert!(
            std::env::var_os("MEDIA_REQUIRE_WASAPI").is_none(),
            "MEDIA_REQUIRE_WASAPI is set but the host has no default render endpoint"
        );
        eprintln!("WASAPI execution skipped: no default render endpoint");
        return;
    }

    let format = AudioFormat {
        sample_rate: 48_000,
        channels: 2,
    };
    let mut output = AudioOutput::new(&format).unwrap();
    let silence = vec![0.0; 48_000 * 2];
    let accepted = output.write(&silence).unwrap() as u64;
    assert!(accepted > 0);
    assert_eq!(output.write(&silence).unwrap(), 0);
    assert_eq!(output.played_frames().unwrap(), 0);
    output.resume().unwrap();

    let deadline = Instant::now() + Duration::from_secs(3);
    while output.played_frames().unwrap() == 0 {
        assert!(Instant::now() < deadline, "device clock did not advance");
        thread::sleep(Duration::from_millis(2));
    }
    output.pause().unwrap();
    let stopped = output.played_frames().unwrap();
    assert!((1..=accepted).contains(&stopped));
    thread::sleep(Duration::from_millis(40));
    assert_eq!(output.played_frames().unwrap(), stopped);
    output.resume().unwrap();
    wait_until_drained(&mut output, accepted);

    // A long empty period cannot count toward a later write.
    thread::sleep(Duration::from_millis(50));
    assert_eq!(output.played_frames().unwrap(), accepted);
    let later = output.write(&silence[..960]).unwrap() as u64;
    assert!(later > 0);
    wait_until_drained(&mut output, accepted + later);

    output.flush().unwrap();
    assert_eq!(output.played_frames().unwrap(), 0);
    let after_flush = output.write(&silence).unwrap() as u64;
    assert!(after_flush > 0);
    wait_until_drained(&mut output, after_flush);

    output.pause().unwrap();
    output.flush().unwrap();
    let paused = output.write(&silence).unwrap() as u64;
    assert!(paused > 0);
    thread::sleep(Duration::from_millis(20));
    assert_eq!(output.played_frames().unwrap(), 0);
    output.resume().unwrap();
    wait_until_drained(&mut output, paused);
    eprintln!("WASAPI execution passed using the default render endpoint");
}

fn wait_until_drained(output: &mut AudioOutput, submitted: u64) {
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut previous = 0;
    loop {
        let played = output.played_frames().unwrap();
        assert!((previous..=submitted).contains(&played));
        if played == submitted {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "WASAPI drain stalled at {played}/{submitted}"
        );
        previous = played;
        thread::sleep(Duration::from_millis(2));
    }
}
