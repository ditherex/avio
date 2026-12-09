//! Interactive Windows D3D11 player with a persistent native window.
#![forbid(unsafe_code)]

#[cfg(windows)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use playback::{PlaybackState, PlayerBuilder, Renderer};
    use std::{
        path::PathBuf,
        sync::Arc,
        time::{Duration, Instant},
    };
    use windows_surface::WindowEvent;

    let mut warp = false;
    let mut path = None;
    for arg in std::env::args_os().skip(1) {
        if arg == "--warp" && !warp {
            warp = true;
        } else if arg == "--help" {
            println!(
                "usage: windows_player [--warp] [FILE]\nO: open | R: reload | Space: pause/replay | Left/Right: seek 5s | Home: restart | Up/Down or wheel: volume | M: mute | F/F11: fullscreen | Esc/Q: quit\nClick in the picture to seek proportionally through a known duration."
            );
            return Ok(());
        } else if path.is_none() && !arg.to_string_lossy().starts_with("--") {
            path = Some(PathBuf::from(arg));
        } else {
            return Err("usage: windows_player [--warp] [FILE]".into());
        }
    }
    let mut output = if warp {
        windows_output::VideoOutput::warp(960, 540, "D3D11 player — O: open file")?
    } else {
        windows_output::VideoOutput::new(960, 540, "D3D11 player — O: open file")?
    };
    output.window().enable_player_menu()?;
    let mut builder = PlayerBuilder::headless();
    builder
        .registry()
        .register_audio_sink(Arc::new(windows_output::AudioFactory));
    let mut player = builder.build();
    let mut current = None::<PathBuf>;
    let mut duration = None::<Duration>;
    let mut status = String::from("O: open a file");
    let mut pending = path;
    let mut first = true;
    let mut last_title = Instant::now();
    loop {
        // Presentation ownership stays here, not in the session, so EOF and
        // unsupported inputs never close the window or stop input dispatch.
        match output.pump() {
            Ok(()) => (),
            Err(playback::Error::InvalidState(message)) if message == "video window was closed" => {
                break;
            }
            Err(error) => return Err(error.into()),
        }
        let mut quit = false;
        for event in output.window().take_events() {
            let action: playback::Result<()> = (|| {
                let key = match event {
                    WindowEvent::Open(path) => {
                        pending = Some(path);
                        return Ok(());
                    }
                    WindowEvent::Wheel(delta) => {
                        player.set_volume(
                            (player.volume() + f32::from(delta) / 120.0 * 0.05).clamp(0.0, 1.0),
                        )?;
                        return Ok(());
                    }
                    WindowEvent::Click { x, .. } => {
                        if let (Some(end), Some((width, _))) =
                            (duration, output.window().client_size()?)
                            && matches!(
                                player.state(),
                                PlaybackState::Playing | PlaybackState::Paused
                            )
                        {
                            player.seek(
                                end.mul_f64((f64::from(x) / f64::from(width)).clamp(0.0, 1.0)),
                            )?;
                        }
                        return Ok(());
                    }
                    WindowEvent::Key(key) => key,
                };
                match key {
                    0x51 | 0x1b => quit = true,
                    0x4f => {
                        let was_playing = player.state() == PlaybackState::Playing;
                        if was_playing {
                            player.pause()?;
                        }
                        let result = output.window().pick_file();
                        if was_playing {
                            player.resume()?;
                        }
                        pending = result?;
                    }
                    0x52 => pending = current.clone(),
                    0x20 => match player.state() {
                        PlaybackState::Playing => player.pause()?,
                        PlaybackState::Paused => player.resume()?,
                        _ => pending = current.clone(),
                    },
                    0x25 | 0x27 | 0x24
                        if matches!(
                            player.state(),
                            PlaybackState::Playing | PlaybackState::Paused
                        ) =>
                    {
                        let target = match key {
                            0x25 => player.position().saturating_sub(Duration::from_secs(5)),
                            0x27 => player.position().saturating_add(Duration::from_secs(5)),
                            _ => Duration::ZERO,
                        };
                        player.seek(target)?;
                    }
                    0x24 => pending = current.clone(),
                    0x26 => player.set_volume((player.volume() + 0.05).min(1.0))?,
                    0x28 => player.set_volume((player.volume() - 0.05).max(0.0))?,
                    0x4d => player.set_muted(!player.muted()),
                    0x46 | 0x7a => output.window_mut().toggle_fullscreen()?,
                    _ => (),
                }
                Ok(())
            })();
            if let Err(error) = action {
                status = format!("{error} — O: open another file");
                eprintln!("{status}");
            }
            last_title = Instant::now() - Duration::from_secs(1);
        }
        if quit {
            break;
        }
        if first && pending.is_none() {
            pending = output.window().pick_file()?;
        }
        first = false;
        if let Some(path) = pending.take() {
            output.flush()?;
            duration = None;
            match player.open(&path) {
                Ok(info) => {
                    duration = info.duration;
                    status = path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned();
                    current = Some(path);
                }
                Err(error) => {
                    status = format!("Cannot open {}: {error} — O: retry", path.display());
                    eprintln!("{status}");
                }
            }
        }
        match player.poll() {
            Ok(outcome) => {
                if let Some(frame) = outcome.video {
                    output.present(&frame)?;
                }
            }
            Err(error) => {
                status = format!("{error} — O: open / R: retry");
                eprintln!("{status}");
            }
        }
        if last_title.elapsed() >= Duration::from_millis(200) {
            let total = duration
                .map(|d| format!("{:.1}", d.as_secs_f64()))
                .unwrap_or_else(|| "?".into());
            output.window().set_title(&format!("{status} | {:?} {:.1}/{total}s | Volume {:.0}% {} | O Open · Space Play · ←/→ Seek · F Fullscreen", player.state(), player.position().as_secs_f64(), player.volume()*100.0, if player.muted() { "MUTED" } else { "" }))?;
            last_title = Instant::now();
        }
        // Wait between bounded polls; no busy loop while paused, minimized, or EOF.
        std::thread::park_timeout(Duration::from_millis(5));
    }
    player.close()?;
    Ok(())
}

#[cfg(not(windows))]
fn main() -> Result<(), &'static str> {
    Err("windows_player requires Windows")
}
