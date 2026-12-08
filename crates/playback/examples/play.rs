//! Play a local file. Interactive commands are pause, resume, seek SECONDS and quit.
use playback::{PlaybackState, PlayerBuilder};
use std::{
    env,
    io::{self, BufRead, IsTerminal},
    path::PathBuf,
    sync::mpsc,
    thread,
    time::Duration,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = env::args_os().skip(1);
    let first = args.next().ok_or("usage: play [--headless] FILE")?;
    let (builder, path) = if first == "--headless" {
        (
            PlayerBuilder::headless(),
            args.next().ok_or("missing media path")?,
        )
    } else {
        (PlayerBuilder::new(), first)
    };
    if args.next().is_some() {
        return Err("expected a single file".into());
    }
    let mut player = builder.build();
    player.open(PathBuf::from(path))?;
    if let Some(selected) = player.selected() {
        eprintln!("Selected components: {selected:?}");
    }
    let (commands, input) = mpsc::channel();
    if io::stdin().is_terminal() {
        thread::spawn(move || {
            for line in io::stdin().lock().lines().map_while(Result::ok) {
                if commands.send(line).is_err() {
                    break;
                }
            }
        });
    }
    let mut audio = 0;
    let mut video = 0;
    loop {
        if let Ok(command) = input.try_recv() {
            match command.trim() {
                "pause" => player.pause()?,
                "resume" => player.resume()?,
                "quit" => break,
                text if text.starts_with("seek ") => {
                    match text[5..]
                        .trim()
                        .parse::<f64>()
                        .ok()
                        .and_then(|s| Duration::try_from_secs_f64(s).ok())
                    {
                        Some(position) => player.seek(position)?,
                        None => eprintln!("seek requires a nonnegative number of seconds"),
                    }
                }
                _ => eprintln!("available commands: pause, resume, seek SECONDS, quit"),
            }
        }
        let outcome = player.poll()?;
        audio += usize::from(outcome.audio.is_some());
        video += usize::from(outcome.video_presented || outcome.video.is_some());
        if outcome.state == PlaybackState::Ended {
            break;
        }
        thread::sleep(Duration::from_millis(1));
    }
    player.close()?;
    println!("closed after {audio} audio blocks and {video} video frames");
    Ok(())
}
