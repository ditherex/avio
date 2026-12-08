//! Present H.264 MP4 or Y4M in a resizable D3D12 window.

#[cfg(windows)]
mod windows;

#[cfg(windows)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use playback::{PlayerBuilder, d3d12::VideoFactory};

    let mut args = std::env::args_os().skip(1);
    let (warp, path) = match args.next() {
        Some(flag) if flag == "--warp" => (true, args.next()),
        path => (false, path),
    };
    if args.next().is_some() {
        return Err("usage: windows_d3d12 [--warp] [FILE]".into());
    }
    let mut builder = PlayerBuilder::headless();
    let renderer = if warp {
        VideoFactory::warp(640, 360, "D3D12 video")
    } else {
        VideoFactory::new(640, 360, "D3D12 video")
    };
    builder
        .registry()
        .register_renderer(std::sync::Arc::new(renderer));
    let presented = windows::run(builder, path, "sample.mp4", |info| info.video.is_some())?;
    println!("Presented {presented} video frames");
    Ok(())
}

#[cfg(not(windows))]
fn main() -> Result<(), &'static str> {
    Err("windows_d3d12 requires Windows")
}
