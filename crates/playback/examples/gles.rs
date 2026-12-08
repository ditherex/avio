//! Present a Y4M file in a resizable X11 window using OpenGL ES.

#[cfg(target_os = "linux")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use playback::{Error, PlaybackState, PlayerBuilder};
    use std::{env, path::PathBuf, sync::Arc, thread, time::Duration};

    let mut args = env::args_os().skip(1);
    let path = args.next().map(PathBuf::from).unwrap_or_else(|| {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/planar.y4m")
    });
    if args.next().is_some() {
        return Err("usage: gles [FILE]".into());
    }

    let mut builder = PlayerBuilder::headless();
    builder
        .registry()
        .register_renderer(Arc::new(linux_gl::VideoFactory::new(
            640,
            360,
            "OpenGL ES video",
        )));
    let mut player = builder.build();
    if player.open(&path)?.video.is_none() {
        return Err("the file has no video stream".into());
    }
    let selected = player
        .selected()
        .expect("an opened session selects components");
    println!("Playing {} with {selected:?}", path.display());
    let mut frames = 0;
    loop {
        let outcome = match player.poll() {
            Ok(outcome) => outcome,
            Err(Error::InvalidState(message)) if message == "video window was closed" => break,
            Err(error) => return Err(error.into()),
        };
        frames += usize::from(outcome.video_presented);
        if outcome.state == PlaybackState::Ended {
            break;
        }
        thread::sleep(Duration::from_millis(2));
    }
    player.close()?;
    println!("Presented {frames} video frames");
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn main() -> Result<(), &'static str> {
    Err("gles requires Linux")
}
