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
