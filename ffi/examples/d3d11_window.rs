//! d3d11_window — Pixel-0 harness: window + swapchain + solid-color present.
//!
//! Step 1b of `docs/22-d3d11-full-path-plan.md`; build order step 2 of
//! `docs/22` §4 (Track A). Proves the window, the `DxgiSwapchain`, and the
//! present tail with no decode involved: each frame clears the backbuffer to
//! a slowly cycling solid color and presents with vsync.
//!
//! winit owns the window (dev-dependency only — the library takes a raw
//! `HWND` as `*mut c_void`; docs/22 §3) and hands its handle over. The
//! `RawWindowHandle::Win32 → HWND` conversion runs through the Mode-B
//! helper (`engine-present` `BorrowedWindow`; docs/24 §3).
//!
//! # Run (Windows box only)
//!
//! ```powershell
//! cargo run -p engine-ffi --example d3d11_window --features engine-gpu-d3d/d3d11 -- 300
//! ```
//!
//! The optional argument is the number of frames to present before exiting
//! (default 300 ≈ 5 s at vsync); closing the window exits early. Every 60th
//! frame is logged so the run transcript shows frames actually advanced.
//! Capture two screenshots a second apart: different solid colors = live
//! present (docs/19 §2.6: transcript + PNG or it didn't happen).
//!
//! Pixel-0 acceptance: the window shows a solid color through the swapchain.
//! Moving video is Pixel 1/2 (Track C) — this binary proves everything
//! underneath it.

#[cfg(not(windows))]
fn main() {
    eprintln!("d3d11_window requires Windows (D3D11 swapchain harness)");
    std::process::exit(1);
}

#[cfg(windows)]
fn main() {
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::DEBUG)
        .init();

    if let Err(e) = run() {
        eprintln!("d3d11_window failed: {e:#}");
        std::process::exit(1);
    }
}

#[cfg(windows)]
fn run() -> anyhow::Result<()> {
    use anyhow::Context as _;

    let budget: u64 = std::env::args()
        .nth(1)
        .map(|a| {
            a.parse().with_context(|| format!("frame budget must be an integer, got {a:?}"))
        })
        .transpose()?
        .unwrap_or(300);

    let event_loop =
        winit::event_loop::EventLoop::new().context("EventLoop::new (no Win32 event loop?)")?;
    let mut app = Pixel0::new(budget);
    event_loop.run_app(&mut app).map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(())
}

/// Pixel-0 application: one window, one device, one swapchain.
#[cfg(windows)]
struct Pixel0 {
    budget: u64,
    window: Option<winit::window::Window>,
    device: Option<engine_gpu_d3d::D3dDevice>,
    swapchain: Option<engine_gpu_d3d::swapchain::DxgiSwapchain>,
    frames: u64,
}

#[cfg(windows)]
impl Pixel0 {
    fn new(budget: u64) -> Self {
        Self {
            budget,
            window: None,
            device: None,
            swapchain: None,
            frames: 0,
        }
    }

    /// Solid color for frame `n`: slow RGB cycle so two screenshots a second
    /// apart are visibly different — the "frames actually advance" evidence.
    fn color_for_frame(n: u64) -> [f32; 4] {
        let t = n as f32 * 0.02;
        [
            0.5 + 0.5 * (t).sin(),
            0.5 + 0.5 * (t * 1.3 + 2.1).sin(),
            0.5 + 0.5 * (t * 0.7 + 4.2).sin(),
            1.0,
        ]
    }
}

#[cfg(windows)]
impl winit::application::ApplicationHandler for Pixel0 {
    fn resumed(&mut self, event_loop: &winit::event_loop::ActiveEventLoop) {
        // `resumed` may fire redundantly; create once (winit docs on the
        // suspend/resume lifecycle).
        if self.window.is_some() {
            return;
        }
        if let Err(e) = self.init(event_loop) {
            // A Pixel-0 harness with no window proves nothing: report and
            // exit rather than spinning the event loop windowless, which
            // would fake a green run.
            eprintln!("d3d11_window init failed: {e:#}");
            event_loop.exit();
        }
    }

    fn window_event(
        &mut self,
        event_loop: &winit::event_loop::ActiveEventLoop,
        window_id: winit::window::WindowId,
        event: winit::event::WindowEvent,
    ) {
        use winit::event::WindowEvent;

        let Some(window) = &self.window else { return };
        if window.id() != window_id {
            return;
        }
        match event {
            WindowEvent::CloseRequested => {
                tracing::info!(frames = self.frames, "window closed");
                event_loop.exit();
            }
            WindowEvent::Resized(size) => {
                if let Some(swapchain) = &mut self.swapchain {
                    if let Err(e) = swapchain.resize(size.width, size.height) {
                        eprintln!("swapchain resize failed: {e:#}");
                        event_loop.exit();
                    }
                }
            }
            WindowEvent::RedrawRequested => {
                let (device, swapchain) = match (&self.device, &self.swapchain) {
                    (Some(d), Some(s)) => (d, s),
                    _ => {
                        event_loop.exit();
                        return;
                    }
                };
                let color = Self::color_for_frame(self.frames);
                if let Err(e) = swapchain.clear(device, color) {
                    eprintln!("clear failed: {e:#}");
                    event_loop.exit();
                    return;
                }
                if let Err(e) = swapchain.present(1) {
                    eprintln!("present failed: {e:#}");
                    event_loop.exit();
                    return;
                }
                self.frames += 1;
                if self.frames % 60 == 0 {
                    tracing::info!(frames = self.frames, "presenting");
                }
                if self.frames >= self.budget {
                    tracing::info!(frames = self.frames, "budget reached, exiting");
                    event_loop.exit();
                    return;
                }
                window.request_redraw();
            }
            _ => {}
        }
    }
}

#[cfg(windows)]
impl Pixel0 {
    fn init(&mut self, event_loop: &winit::event_loop::ActiveEventLoop) -> anyhow::Result<()> {
        use anyhow::Context as _;

        let attrs = winit::window::Window::default_attributes()
            .with_title("avio pixel-0 (D3D11 swapchain)")
            .with_inner_size(winit::dpi::PhysicalSize::new(1280u32, 720u32));
        let window = event_loop
            .create_window(attrs)
            .context("create_window")?;
        let size = window.inner_size();

        // SAFETY: `D3dDevice::create_d3d11(None)` creates its own device
        // (no borrowed pointer, so no caller contract beyond the call).
        // WARP fallback inside keeps this runnable on headless CI boxes;
        // pixel evidence still needs the Intel box (docs/19 §1a).
        let device = unsafe { engine_gpu_d3d::D3dDevice::create_d3d11(None) }
            .context("D3D11 device creation")?;

        // Mode-B window helper (`present/src/window.rs`): the library never
        // names toolkit types, so the harness converts the winit window to
        // a borrowed raw pair plus size, then passes the plain `HWND`.
        let borrowed = engine_present::BorrowedWindow::from_toolkit(
            &window,
            size.width,
            size.height,
        )
        .context("raw window handles")?;
        let hwnd = borrowed.expect_hwnd_ptr()?;

        let swapchain = engine_gpu_d3d::swapchain::DxgiSwapchain::create_or_resize(
            &device,
            hwnd,
            borrowed.width(),
            borrowed.height(),
        )
        .context("DxgiSwapchain::create_or_resize")?;

        tracing::info!(
            width = size.width,
            height = size.height,
            adapter = ?device.adapter(),
            "pixel-0 harness ready"
        );
        window.request_redraw();
        self.window = Some(window);
        // Drop order (reverse declaration) releases the swapchain before the
        // device — tidy, though COM refcounting would survive either order.
        self.device = Some(device);
        self.swapchain = Some(swapchain);
        Ok(())
    }
}
