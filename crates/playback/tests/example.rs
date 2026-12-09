use std::{path::Path, process::Command};

#[test]
fn example_presents_the_portable_video_fixture() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/planar.y4m");
    let output = Command::new(env!("CARGO"))
        .args([
            "run",
            "--locked",
            "-q",
            "-p",
            "playback",
            "--example",
            "play",
            "--",
            "--headless",
        ])
        .arg(fixture)
        .output()
        .expect("launch example");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = String::from_utf8(output.stdout).unwrap();
    let frames: usize = report
        .rsplit(" and ")
        .next()
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .parse()
        .unwrap();
    assert!(frames > 0, "expected a decoded frame: {report}");
}

#[cfg(windows)]
#[test]
fn windows_video_example_plays_default_fixture_with_warp() {
    let output = Command::new(env!("CARGO"))
        .args([
            "run",
            "--locked",
            "-q",
            "-p",
            "playback",
            "--example",
            "windows_video",
            "--",
            "--warp",
        ])
        .output()
        .expect("launch windows_video example");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = String::from_utf8(output.stdout).unwrap();
    assert!(
        report.contains("sample.mp4"),
        "expected default MP4 fixture in output: {report}"
    );
}

#[cfg(windows)]
#[test]
fn windows_audio_example_validates_arguments() {
    let output = Command::new(env!("CARGO"))
        .args([
            "run",
            "--locked",
            "-q",
            "-p",
            "playback",
            "--example",
            "windows_audio",
            "--",
            "a",
            "b",
        ])
        .output()
        .expect("launch windows_audio example");
    assert!(!output.status.success(), "extra args must fail");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("usage: windows_audio [FILE]"),
        "unexpected stderr: {stderr}"
    );
}

#[cfg(not(windows))]
#[test]
fn windows_examples_report_platform_requirement() {
    for (example, expected) in [
        ("windows_audio", "windows_audio requires Windows"),
        ("windows_player", "windows_player requires Windows"),
        ("windows_video", "windows_video requires Windows"),
    ] {
        let output = Command::new(env!("CARGO"))
            .args([
                "run",
                "--locked",
                "-q",
                "-p",
                "playback",
                "--example",
                example,
            ])
            .output()
            .expect("launch windows example");
        assert!(
            !output.status.success(),
            "{example} should fail off Windows"
        );
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(
            stderr.contains(expected),
            "expected '{expected}' in stderr for {example}, got: {stderr}"
        );
    }
}
