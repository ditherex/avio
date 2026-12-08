//! Play a PCM WAV or AAC track on the default WASAPI endpoint.

#[cfg(windows)]
mod windows;

#[cfg(windows)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let path = args.next();
    if args.next().is_some() {
        return Err("usage: windows_audio [FILE]".into());
    }
    let mut builder = playback::PlayerBuilder::headless();
    builder
        .registry()
        .register_audio_sink(std::sync::Arc::new(windows_output::AudioFactory));
    windows::run(builder, path, "pcm.wav", |info| info.audio.is_some())?;
    Ok(())
}

#[cfg(not(windows))]
fn main() -> Result<(), &'static str> {
    Err("windows_audio requires Windows")
}
