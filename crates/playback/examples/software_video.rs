//! Present CPU video in a resizable X11 or Windows GDI window.

#[cfg(any(windows, target_os = "linux"))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::thread;
    use std::time::Duration;

    use playback::{Error, PlaybackState, PlayerBuilder};

    let mut args = std::env::args_os().skip(1);
    let path = args.next().map(PathBuf::from).unwrap_or_else(|| {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/planar.y4m")
    });
    if args.next().is_some() {
        return Err("usage: software_video [FILE]".into());
    }

    let mut builder = PlayerBuilder::headless();
    builder
        .registry()
        .register_renderer(Arc::new(software_video::VideoFactory::new(
            640,
            360,
            "Software video",
        )));
    let mut player = builder.build();
    if player.open(&path)?.video.is_none() {
        return Err("the file has no video stream".into());
    }
    let selected = player.selected().expect("opened playback has components");
    if selected.renderer.as_deref() != Some(software_video::RENDERER_ID) {
        return Err("the software renderer does not support this video format".into());
    }

    println!("Playing {} with {selected:?}", path.display());
    let mut frames = 0;
    loop {
        match player.poll() {
            Ok(outcome) => {
                frames += usize::from(outcome.video_presented);
                if outcome.state == PlaybackState::Ended {
                    break;
                }
                thread::sleep(Duration::from_millis(2));
            }
            Err(Error::InvalidState(message)) if message == "video window was closed" => break,
            Err(error) => return Err(error.into()),
        }
    }
    player.close()?;
    println!("Closed after presenting {frames} video frames");
    Ok(())
}

#[cfg(not(any(windows, target_os = "linux")))]
fn main() -> Result<(), &'static str> {
    Err("software_video requires Linux or Windows")
}
