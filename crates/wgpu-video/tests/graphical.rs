//! Real X11/Vulkan regression coverage, not an offscreen shader reimplementation.
//! Run with scripts/test-wgpu-x11.sh. Missing display/driver/capture tools fail.
#![cfg(all(target_os = "linux", feature = "vulkan"))]
#![forbid(unsafe_code)]

use std::{
    cell::Cell,
    io::Write,
    os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt},
    path::PathBuf,
    process::Command,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use playback::{
    Clock, ColorMatrix, ColorRange, Error, PixelFormat, PlaybackState, Player, PlayerBuilder,
    Renderer, RendererFactory, VideoData, VideoFormat, VideoFrame, VideoPlane,
};
use wgpu_video::VideoFactory;
use winit::{
    application::ApplicationHandler,
    dpi::PhysicalSize,
    event::WindowEvent,
    event_loop::{ActiveEventLoop, EventLoop},
    platform::{pump_events::EventLoopExtPumpEvents, x11::EventLoopBuilderExtX11},
    raw_window_handle::{HasWindowHandle, RawWindowHandle},
    window::{Window, WindowId},
};

const WIDTH: u32 = 5;
const HEIGHT: u32 = 3;
const WAIT: Duration = Duration::from_secs(5);

#[derive(Default)]
struct Host {
    window: Option<Arc<Window>>,
}

impl ApplicationHandler for Host {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_none() {
            self.window = Some(Arc::new(
                event_loop
                    .create_window(
                        Window::default_attributes()
                            .with_title("Vulkan public API regression")
                            .with_inner_size(PhysicalSize::new(150, 90)),
                    )
                    .expect("create X11 test window"),
            ));
        }
    }

    fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, _: WindowEvent) {}
}

struct Desktop {
    events: EventLoop<()>,
    host: Host,
    window: Arc<Window>,
}

impl Desktop {
    fn new() -> Self {
        let mut events = EventLoop::builder()
            .with_x11()
            .with_any_thread(true)
            .build()
            .expect("X11 is required: use scripts/test-wgpu-x11.sh");
        let mut host = Host::default();
        events.pump_app_events(Some(Duration::ZERO), &mut host);
        let window = Arc::clone(
            host.window
                .as_ref()
                .expect("resumed creates the X11 window"),
        );
        Self {
            events,
            host,
            window,
        }
    }

    fn pump(&mut self) {
        self.events
            .pump_app_events(Some(Duration::from_millis(10)), &mut self.host);
    }

    fn resize(&mut self, width: u32, height: u32) {
        let size = PhysicalSize::new(width, height);
        let _ = self.window.request_inner_size(size);
        let deadline = Instant::now() + WAIT;
        while self.window.inner_size() != size {
            assert!(Instant::now() < deadline, "X11 resize did not complete");
            self.pump();
        }
        self.pump();
    }

    fn capture(&self) -> Vec<u8> {
        let RawWindowHandle::Xlib(handle) = self.window.window_handle().unwrap().as_raw() else {
            panic!("test requires an Xlib window");
        };
        let output = Command::new("import")
            .args([
                "-window",
                &handle.window.to_string(),
                "-depth",
                "8",
                "rgb:-",
            ])
            .output()
            .expect("install ImageMagick for X11 pixel readback");
        assert!(
            output.status.success(),
            "X11 capture failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let size = self.window.inner_size();
        assert_eq!(output.stdout.len(), (size.width * size.height * 3) as usize);
        output.stdout
    }

    fn expect_pixels(
        &mut self,
        label: &str,
        mut service: impl FnMut(),
        expected: impl Fn(u32, u32) -> [u8; 3],
    ) {
        let deadline = Instant::now() + WAIT;
        loop {
            self.pump();
            service();
            let bytes = self.capture();
            let size = self.window.inner_size();
            // All 15 texel centers, including the odd final row/column, and bars.
            let image_height = size.width * HEIGHT / WIDTH;
            let top = (size.height - image_height) / 2;
            let mut mismatch = None;
            for y in 0..HEIGHT {
                for x in 0..WIDTH {
                    let px = (2 * x + 1) * size.width / (2 * WIDTH);
                    let py = top + (2 * y + 1) * image_height / (2 * HEIGHT);
                    let offset = ((py * size.width + px) * 3) as usize;
                    let actual = &bytes[offset..offset + 3];
                    let wanted = expected(x, y);
                    if actual.iter().zip(wanted).any(|(&a, b)| a.abs_diff(b) > 2) {
                        mismatch = Some(format!("texel ({x},{y}): {actual:?} != {wanted:?}"));
                    }
                }
            }
            if top > 0 {
                for py in [0, size.height - 1] {
                    let offset = ((py * size.width + size.width / 2) * 3) as usize;
                    if bytes[offset..offset + 3] != [0, 0, 0] {
                        mismatch = Some(format!("nonblack letterbox at y={py}"));
                    }
                }
            }
            if mismatch.is_none() {
                return;
            }
            assert!(Instant::now() < deadline, "{label}: {}", mismatch.unwrap());
        }
    }
}

fn format(pixel_format: PixelFormat, matrix: ColorMatrix, range: ColorRange) -> VideoFormat {
    VideoFormat {
        width: WIDTH,
        height: HEIGHT,
        pixel_format,
        matrix,
        range,
    }
}

// Generated here: deliberately nonuniform, independently owned test data.
fn yuv(x: u32, y: u32) -> [u8; 3] {
    [
        (40 + 11 * x + 17 * y) as u8,
        (70 + 25 * (x / 2) + 13 * (y / 2)) as u8,
        (180 - 19 * (x / 2) - 11 * (y / 2)) as u8,
    ]
}

fn packed(x: u32, y: u32) -> [u8; 3] {
    [
        (30 + 41 * x) as u8,
        (20 + 83 * y) as u8,
        (210 - 23 * x - 17 * y) as u8,
    ]
}

// Independent inverse YCbCr reference: coefficients in RGB order, evaluated
// in f64. No production shader, conversion function or private module is used.
fn reference(matrix: ColorMatrix, range: ColorRange, samples: [u8; 3]) -> [u8; 3] {
    let [y, u, v] = samples.map(f64::from);
    let (y, u, v) = match range {
        ColorRange::Limited => ((y - 16.0) / 219.0, (u - 128.0) / 224.0, (v - 128.0) / 224.0),
        ColorRange::Full => (y / 255.0, (u - 128.0) / 255.0, (v - 128.0) / 255.0),
    };
    let (rv, gu, gv, bu) = match matrix {
        ColorMatrix::Bt601 => (1.402, -0.344136286, -0.714136286, 1.772),
        ColorMatrix::Bt709 => (1.5748, -0.187324273, -0.468124273, 1.8556),
        ColorMatrix::Bt2020 => (1.4746, -0.164553127, -0.571353127, 1.8814),
    };
    [y + rv * v, y + gu * u + gv * v, y + bu * u]
        .map(|value| (value.clamp(0.0, 1.0) * 255.0).round() as u8)
}

fn plane(
    width: u32,
    height: u32,
    channels: usize,
    sample: impl Fn(u32, u32) -> Vec<u8>,
) -> VideoPlane {
    let row = width as usize * channels;
    let stride = row + 8; // Poisoned padding; final row intentionally unpadded.
    let mut bytes = vec![0xed; (height as usize - 1) * stride + row];
    for y in 0..height {
        for x in 0..width {
            let offset = y as usize * stride + x as usize * channels;
            bytes[offset..offset + channels].copy_from_slice(&sample(x, y));
        }
    }
    VideoPlane {
        width,
        height,
        stride,
        bytes,
    }
}

fn frame(format: VideoFormat) -> VideoFrame {
    let luma = || plane(WIDTH, HEIGHT, 1, |x, y| vec![yuv(x, y)[0]]);
    let chroma = |index| {
        plane(WIDTH.div_ceil(2), HEIGHT.div_ceil(2), 1, |x, y| {
            vec![yuv(2 * x, 2 * y)[index]]
        })
    };
    let planes = match format.pixel_format {
        PixelFormat::Yuv420p => vec![luma(), chroma(1), chroma(2)],
        PixelFormat::Nv12 => vec![
            luma(),
            plane(WIDTH.div_ceil(2), HEIGHT.div_ceil(2), 2, |x, y| {
                yuv(2 * x, 2 * y)[1..].to_vec()
            }),
        ],
        PixelFormat::Rgba8 | PixelFormat::Bgra8 => vec![plane(WIDTH, HEIGHT, 4, |x, y| {
            let [r, g, b] = packed(x, y);
            if format.pixel_format == PixelFormat::Rgba8 {
                vec![r, g, b, 255]
            } else {
                vec![b, g, r, 255]
            }
        })],
    };
    VideoFrame {
        timestamp: Duration::ZERO,
        format,
        data: VideoData::Cpu(planes),
    }
}

#[test]
fn vulkan_window_pixels_and_playback_lifecycle() {
    let mut desktop = Desktop::new();
    for layout in [PixelFormat::Yuv420p, PixelFormat::Nv12] {
        for matrix in [ColorMatrix::Bt601, ColorMatrix::Bt709, ColorMatrix::Bt2020] {
            for range in [ColorRange::Limited, ColorRange::Full] {
                let picture = frame(format(layout, matrix, range));
                let mut renderer = VideoFactory::new(Arc::clone(&desktop.window), 150, 90)
                    .create(&picture.format)
                    .expect("Vulkan presentation is required, not skipped");
                renderer.present(&picture).unwrap();
                desktop.expect_pixels(
                    &format!("{layout:?}/{matrix:?}/{range:?} padded odd frame"),
                    || renderer.pump().unwrap(),
                    |x, y| reference(matrix, range, yuv(x, y)),
                );
                eprintln!("readback passed: {layout:?}/{matrix:?}/{range:?}");
            }
        }
    }
    for layout in [PixelFormat::Rgba8, PixelFormat::Bgra8] {
        let picture = frame(format(layout, ColorMatrix::Bt709, ColorRange::Full));
        let mut renderer = VideoFactory::new(Arc::clone(&desktop.window), 150, 90)
            .create(&picture.format)
            .unwrap();
        renderer.present(&picture).unwrap();
        desktop.expect_pixels(
            "packed padded odd frame",
            || renderer.pump().unwrap(),
            packed,
        );
        assert!(matches!(
            renderer.resize(u32::MAX, u32::MAX),
            Err(Error::Unsupported(_))
        ));
        // Rejected direct resize must leave the old surface usable.
        renderer.present(&picture).unwrap();
        desktop.expect_pixels(
            "direct oversize resize is failure-atomic",
            || renderer.pump().unwrap(),
            packed,
        );
        // Suppressed acquisition must keep the newest CPU picture, not upload
        // repeatedly into an unsubmitted wgpu queue.
        renderer.resize(0, 0).unwrap();
        for _ in 0..48 {
            renderer.present(&picture).unwrap();
        }
        assert!(renderer.presentation_pending());
        let mut newest = picture.clone();
        let VideoData::Cpu(planes) = &mut newest.data else {
            unreachable!()
        };
        for row in 0..HEIGHT as usize {
            for column in 0..WIDTH as usize {
                let offset = row * planes[0].stride + column * 4;
                planes[0].bytes[offset..offset + 4].copy_from_slice(&[17, 17, 17, 255]);
            }
        }
        renderer.present(&newest).unwrap();
        renderer.resize(150, 90).unwrap();
        desktop.expect_pixels(
            "newest staged frame",
            || renderer.pump().unwrap(),
            |_, _| [17; 3],
        );
        assert!(!renderer.presentation_pending());
        renderer.flush().unwrap();
        assert!(!renderer.presentation_pending());
        desktop.expect_pixels(
            "flush clears visible frame",
            || renderer.pump().unwrap(),
            |_, _| [0; 3],
        );
        renderer.resize(0, 0).unwrap();
        renderer.present(&picture).unwrap();
        renderer.flush().unwrap();
        renderer.resize(150, 90).unwrap();
        desktop.expect_pixels(
            "flush discards staged frame",
            || renderer.pump().unwrap(),
            |_, _| [0; 3],
        );
    }
    let mut tall = frame(format(
        PixelFormat::Rgba8,
        ColorMatrix::Bt709,
        ColorRange::Full,
    ));
    tall.format.width = 1;
    tall.format.height = 3;
    tall.data = VideoData::Cpu(vec![plane(1, 3, 4, |_, _| vec![35, 60, 90, 255])]);
    let mut renderer = VideoFactory::new(Arc::clone(&desktop.window), 150, 90)
        .create(&tall.format)
        .unwrap();
    renderer.present(&tall).unwrap();
    let deadline = Instant::now() + WAIT;
    loop {
        desktop.pump();
        renderer.pump().unwrap();
        let pixels = desktop.capture();
        let center = ((45 * 150 + 75) * 3) as usize;
        let left = ((45 * 150 + 1) * 3) as usize;
        let right = ((45 * 150 + 148) * 3) as usize;
        if pixels[center..center + 3] == [35, 60, 90]
            && pixels[left..left + 3] == [0; 3]
            && pixels[right..right + 3] == [0; 3]
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "fit-to-height/pillarbox readback failed"
        );
    }
    drop(renderer);
    player_lifecycle(&mut desktop);
    deferred_player_eof(&mut desktop);
}

struct ManualClock(Rc<Cell<Duration>>);
impl Clock for ManualClock {
    fn now(&self) -> Duration {
        self.0.get()
    }
}

struct Fixture {
    directory: PathBuf,
    path: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        // Original runtime-generated fixture: three 5x3 neutral YUV420 frames
        // at 1 fps. No downloaded or opaque binary asset.
        // Exclusive directory creation never follows a pre-existing symlink.
        // Set 0700 atomically (not with a later chmod), so another account
        // cannot plant a fixture entry between directory creation and open.
        // Do not trust an inherited TMPDIR whose shared parent might allow
        // another account to replace our private directory entry.
        let parent = std::path::Path::new("/tmp");
        let metadata = std::fs::symlink_metadata(parent).unwrap();
        assert!(
            metadata.is_dir()
                && metadata.uid() == 0
                && (metadata.permissions().mode() & 0o022 == 0
                    || metadata.permissions().mode() & 0o1000 != 0),
            "fixtures require real root-owned /tmp, sticky if group/other-writable"
        );
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let mut directory = None;
        for attempt in 0..128 {
            let candidate = parent.join(format!(
                "wgpu-video-{}-{nonce}-{attempt}",
                std::process::id()
            ));
            match std::fs::DirBuilder::new().mode(0o700).create(&candidate) {
                Ok(()) => {
                    directory = Some(candidate);
                    break;
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("create private fixture directory: {error}"),
            }
        }
        let directory = directory.expect("private fixture directory collisions");
        let fixture = Self {
            path: directory.join("fixture.y4m"),
            directory,
        };
        let mut bytes =
            b"YUV4MPEG2 W5 H3 F1:1 Ip C420 XCOLORRANGE=FULL XCOLORMATRIX=BT709\n".to_vec();
        for luma in [51, 102, 153] {
            bytes.extend_from_slice(b"FRAME\n");
            bytes.extend_from_slice(&[luma; 15]);
            bytes.extend_from_slice(&[128; 12]);
        }
        // create_new rejects any existing entry, including a symlink, and
        // never truncates a file even if this helper is changed in the future.
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&fixture.path)
            .unwrap()
            .write_all(&bytes)
            .unwrap();
        fixture
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

fn player_lifecycle(desktop: &mut Desktop) {
    let fixture = Fixture::new();
    let mut builder = PlayerBuilder::headless();
    builder
        .registry()
        .register_renderer(Arc::new(VideoFactory::new(
            Arc::clone(&desktop.window),
            150,
            90,
        )));
    let time = Rc::new(Cell::new(Duration::ZERO));
    let mut player = Player::with_clock(
        builder.registry().clone(),
        Box::new(ManualClock(Rc::clone(&time))),
    );
    player.open(&fixture.path).unwrap();
    assert_eq!(
        player.selected().unwrap().renderer.as_deref(),
        Some(wgpu_video::RENDERER_ID)
    );
    assert!(player.poll().unwrap().video_presented);
    desktop.expect_pixels(
        "first Player frame",
        || {
            player.poll().unwrap();
        },
        |_, _| [51; 3],
    );
    player.pause().unwrap();
    let frozen = player.position();
    time.set(Duration::from_secs(10));
    desktop.resize(180, 120);
    player.resize(180, 120).unwrap();
    desktop.expect_pixels(
        "paused resize and black bars",
        || {
            let outcome = player.poll().unwrap();
            assert_eq!(outcome.state, PlaybackState::Paused);
            assert_eq!(outcome.position, frozen);
            assert!(!outcome.video_presented);
        },
        |_, _| [51; 3],
    );
    player.seek(Duration::from_secs(1)).unwrap();
    assert_eq!(player.state(), PlaybackState::Paused);
    desktop.expect_pixels(
        "paused seek flush",
        || {
            player.poll().unwrap();
        },
        |_, _| [0; 3],
    );
    player.resume().unwrap();
    assert!(player.poll().unwrap().video_presented);
    desktop.expect_pixels(
        "seek target frame, not stale first frame",
        || {
            player.poll().unwrap();
        },
        |_, _| [102; 3],
    );
    time.set(Duration::from_secs(11));
    assert!(player.poll().unwrap().video_presented);
    desktop.expect_pixels(
        "final decoded frame",
        || {
            player.poll().unwrap();
        },
        |_, _| [153; 3],
    );
    time.set(Duration::from_secs(12));
    let outcome = player.poll().unwrap();
    assert_eq!(outcome.state, PlaybackState::Ended);
    assert_eq!(outcome.position, Duration::from_secs(3));
    assert!(!player.poll().unwrap().video_presented);
    // Reopen proves resources were released at EOF.
    player.open(&fixture.path).unwrap();
    assert!(player.poll().unwrap().video_presented);
    assert!(matches!(
        player.resize(u32::MAX, u32::MAX),
        Err(Error::Unsupported(_))
    ));
    assert_eq!(player.state(), PlaybackState::Failed);
    // Player intentionally treats every delegated output error as terminal;
    // a fresh open reconstructs the renderer with the original valid size.
    player.open(&fixture.path).unwrap();
    assert!(player.poll().unwrap().video_presented);
    player.close().unwrap();
    assert_eq!(player.state(), PlaybackState::Closed);
    eprintln!("Player pause/resize/seek/flush/EOF/reopen and resize rejection passed");
}

fn deferred_player_eof(desktop: &mut Desktop) {
    desktop.resize(150, 90);
    let fixture = Fixture::new();
    let mut builder = PlayerBuilder::headless();
    builder
        .registry()
        .register_renderer(Arc::new(VideoFactory::new(
            Arc::clone(&desktop.window),
            0,
            0,
        )));
    let time = Rc::new(Cell::new(Duration::ZERO));
    let mut player = Player::with_clock(
        builder.registry().clone(),
        Box::new(ManualClock(Rc::clone(&time))),
    );
    player.open(&fixture.path).unwrap();
    assert!(
        !player.poll().unwrap().video_presented,
        "zero-size draw is not a presentation"
    );
    player.pause().unwrap();
    player.resize(150, 90).unwrap();
    let outcome = player.poll().unwrap();
    assert_eq!(outcome.state, PlaybackState::Paused);
    assert!(
        outcome.video_presented,
        "paused resize completion must reach the host"
    );
    assert!(
        !player.poll().unwrap().video_presented,
        "completion is reported once"
    );
    desktop.expect_pixels(
        "paused deferred completion",
        || {
            player.poll().unwrap();
        },
        |_, _| [51; 3],
    );
    player.close().unwrap();

    player.open(&fixture.path).unwrap();
    assert!(!player.poll().unwrap().video_presented);
    time.set(Duration::from_secs(3));
    let deferred = player.poll().unwrap();
    assert_eq!(
        deferred.state,
        PlaybackState::Playing,
        "EOF must not drop the pending final frame"
    );
    assert!(!deferred.video_presented);
    assert_eq!(player.poll().unwrap().state, PlaybackState::Playing);
    player.resize(150, 90).unwrap();
    desktop.expect_pixels("final deferred picture before EOF", || {}, |_, _| [153; 3]);
    let completed = player.poll().unwrap();
    assert!(completed.video_presented);
    assert_eq!(completed.state, PlaybackState::Ended);
    assert!(!player.poll().unwrap().video_presented);
    eprintln!("Real Vulkan deferred EOF and paused resize completion passed");
}

#[test]
fn unavailable_vulkan_falls_back_in_a_fresh_process() {
    const CHILD: &str = "MEDIA_WGPU_INVALID_ICD_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "unavailable_vulkan_falls_back_in_a_fresh_process",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("VK_DRIVER_FILES", "/nonexistent-media-vulkan-icd.json")
            .env("VK_ICD_FILENAMES", "/nonexistent-media-vulkan-icd.json")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let desktop = Desktop::new();
    let factory = VideoFactory::new(Arc::clone(&desktop.window), 150, 90);
    let video = format(PixelFormat::Yuv420p, ColorMatrix::Bt709, ColorRange::Full);
    match factory.create(&video) {
        Err(Error::Unsupported(_)) => {}
        Err(error) => {
            panic!("missing Vulkan must be Unsupported so selection can continue: {error:?}")
        }
        Ok(_) => panic!("invalid ICD unexpectedly created a Vulkan renderer"),
    }
    let fixture = Fixture::new();
    let mut builder = PlayerBuilder::headless();
    builder.registry().register_renderer(Arc::new(factory));
    builder
        .registry()
        .register_renderer(Arc::new(FallbackFactory));
    let mut player = builder.build();
    player.open(&fixture.path).unwrap();
    assert_eq!(
        player.selected().unwrap().renderer.as_deref(),
        Some("zz.test-fallback")
    );
    assert!(player.poll().unwrap().video_presented);
    player.close().unwrap();
}

struct FallbackFactory;
impl RendererFactory for FallbackFactory {
    fn id(&self) -> &str {
        "zz.test-fallback"
    }
    fn supports(&self, _: &VideoFormat) -> bool {
        true
    }
    fn create(&self, _: &VideoFormat) -> playback::Result<Box<dyn Renderer>> {
        Ok(Box::new(Fallback))
    }
}
struct Fallback;
impl Renderer for Fallback {
    fn present(&mut self, _: &VideoFrame) -> playback::Result<()> {
        Ok(())
    }
    fn resize(&mut self, _: u32, _: u32) -> playback::Result<()> {
        Ok(())
    }
}

#[test]
fn graphical_example_presents_and_reaches_eof() {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/planar.y4m");
    let output = Command::new("timeout")
        .args([
            "30s",
            env!("CARGO"),
            "run",
            "--locked",
            "--quiet",
            "-p",
            "wgpu-video",
            "--features",
            "vulkan",
            "--example",
            "play_wgpu",
            "--",
        ])
        .arg(fixture)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "example failed/timed out:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    let frames: usize = stdout
        .trim()
        .strip_prefix("closed after ")
        .and_then(|line| line.strip_suffix(" video frames"))
        .expect("example must report EOF")
        .parse()
        .unwrap();
    // A loaded runner may legitimately coalesce due frames.
    assert!((1..=4).contains(&frames), "{stdout}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("Selected renderer: wgpu.vulkan"));
}

#[test]
fn generated_fixture_is_private_exclusive_and_cleaned_up() {
    let fixture = Fixture::new();
    assert_eq!(
        std::fs::metadata(&fixture.directory)
            .unwrap()
            .permissions()
            .mode()
            & 0o077,
        0,
        "fixture directory must not grant group or other access"
    );
    assert_eq!(
        fixture.directory.parent(),
        Some(std::path::Path::new("/tmp"))
    );
    assert_eq!(fixture.path.parent(), Some(fixture.directory.as_path()));
    let before = std::fs::read(&fixture.path).unwrap();
    assert_eq!(
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&fixture.path)
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::AlreadyExists
    );
    assert_eq!(std::fs::read(&fixture.path).unwrap(), before);
    let directory = fixture.directory.clone();
    drop(fixture);
    assert!(!directory.exists());
}
