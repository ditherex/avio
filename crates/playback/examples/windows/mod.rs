use std::{env, path::PathBuf, thread, time::Duration};

use playback::{Error, MediaInfo, PlaybackState, PlayerBuilder};

pub fn run(
    builder: PlayerBuilder,
    path: Option<std::ffi::OsString>,
    fixture: &str,
    validate: impl FnOnce(MediaInfo) -> bool,
) -> Result<usize, Box<dyn std::error::Error>> {
    let path = path.map(PathBuf::from).unwrap_or_else(|| {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures")
            .join(fixture)
    });
    let mut player = builder.build();
    if !validate(player.open(&path)?) {
        return Err("the file has no stream for this example".into());
    }
    let selected = player
        .selected()
        .expect("an opened session selects components");
    println!("Playing {} with {selected:?}", path.display());
    let mut presented = 0;
    loop {
        match player.poll() {
            Ok(outcome) => {
                presented += usize::from(outcome.video_presented);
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
    Ok(presented)
}
