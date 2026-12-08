//! Present H.264 MP4 or Y4M in a resizable D3D11 window.

#[cfg(windows)]
mod windows;

#[cfg(windows)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let first = args.next();
    let (warp, path) = match first {
        Some(flag) if flag == "--warp" => (true, args.next()),
        path => (false, path),
    };
    if args.next().is_some() {
        return Err("usage: windows_video [--warp] [FILE]".into());
    }
    let mut builder = playback::PlayerBuilder::headless();
    let renderer = if warp {
        windows_output::VideoFactory::warp(960, 540, "D3D11 video")
    } else {
        windows_output::VideoFactory::new(960, 540, "D3D11 video")
    };
    builder
        .registry()
        .register_renderer(std::sync::Arc::new(renderer));
    windows::run(builder, path, "sample.mp4", |info| info.video.is_some())?;
    Ok(())
}

#[cfg(not(windows))]
fn main() -> Result<(), &'static str> {
    Err("windows_video requires Windows")
}
