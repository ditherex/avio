//! d3d11_player — Pixel-1/2 harness: open a window, play a file in it.
//!
//! Step 2 of `docs/22-d3d11-full-path-plan.md` §4 (Tracks C/D): where
//! `d3d11_window` proves the swapchain with a solid color, this binary
//! proves the whole engine through the **public C ABI** — create, attach,
//! load, play, acquire, present, release — driven by a real consumer loop.
//! It is the Pixel-1 (Tier-2 software decode) and Pixel-2 (D3D11VA native)
//! runbook runner: unblocks the "moving `testsrc2` on screen" evidence that
//! `docs/18-live-environment-tests.md` §4 requires.
//!
//! This is box-validation tooling, NOT a product player (see the 2026-10-13
//! entry in `docs/04-decisions.md`): no playlist UI, no config, no scripting,
//! no IPC. winit owns the window (dev-dependency only); the engine takes a
//! raw `HWND` plus a file path and does everything else.
//!
//! # Run (Windows box only)
//!
//! ```powershell
//! # Tier-2 software path first (P1), then the HW path (P2) — same binary:
//! cargo run -p engine-ffi --example d3d11_player --features d3d11,engine-interop/windows-d3d11va-d3d -- "$env:TEMP\pixel1.mp4"
//! ```
//!
//! The `engine-interop/windows-d3d11va-d3d` row implies `engine-decode/ffmpeg`
//! (needs the Windows FFmpeg 8.1 shared build + `FFMPEG_DIR`; see
//! `scripts/windows/README.md`). Without it only the stub context builds and
//! every frame fails clean — never silent.
//!
//! Controls: `Space` pause/resume, `Left`/`Right` seek ∓5 s, `Esc` or window
//! close quits. End of file prints a message and exits.
//!
//! Pixel-1 acceptance: moving video, acquire dims agree with the container,
//! post-seek frames obey the lower-bound PTS rule (same as `smoke.c` — no
//! proximity asserts). Pixel-2 adds: AddRef-only evidence, clean debug-layer
//! log, PNG artifact (`docs/18` §4 + §9: transcript + PNG or it didn't happen).

#[cfg(not(windows))]
fn main() {
    eprintln!("d3d11_player requires Windows (D3D11 file-playback harness)");
    std::process::exit(1);
}

#[cfg(windows)]
fn main() {
    // `RUST_LOG` controls verbosity (`engine_ffi=debug` surfaces the
    // pipeline-depths telemetry); default stays INFO so normal runs are
    // quiet. Requires the `env-filter` dev-dependency below.
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    if let Err(e) = run() {
        eprintln!("d3d11_player failed: {e:#}");
        std::process::exit(1);
    }
}

/// Event ids used here (values from `ffi/include/engine.h`, never invented).
#[cfg(windows)]
mod ev {
    pub const END_OF_FILE: u32 = 1;
    pub const ERROR: u32 = 6;
    pub const STATE_PAUSED: i32 = 2;
}

/// Owned engine context: destroys the engine when the player exits.
#[cfg(windows)]
struct EngineHandle(*mut engine_ffi::EngineCtx);

// The handle lives on the main thread only (winit drives everything there).
#[cfg(windows)]
unsafe impl Send for EngineHandle {}

#[cfg(windows)]
impl Drop for EngineHandle {
    fn drop(&mut self) {
        // SAFETY: created by `engine_create` below, never destroyed before.
        unsafe { engine_ffi::engine_destroy(self.0) };
    }
}

#[cfg(windows)]
fn last_error(ctx: *const engine_ffi::EngineCtx) -> String {
    // SAFETY: `engine_last_error` accepts null and returns either a live
    // NUL-terminated string or null on total failure.
    let p = unsafe { engine_ffi::engine_last_error(ctx) };
    if p.is_null() {
        return "unknown error".to_string();
    }
    // SAFETY: non-null per the contract above.
    unsafe { std::ffi::CStr::from_ptr(p) }
        .to_string_lossy()
        .into_owned()
}

#[cfg(windows)]
fn check(
    rc: std::os::raw::c_int,
    ctx: *mut engine_ffi::EngineCtx,
    what: &str,
) -> anyhow::Result<()> {
    if rc == 0 {
        return Ok(());
    }
    anyhow::bail!("{what} failed (rc={rc}): {}", last_error(ctx as *const _));
}

#[cfg(windows)]
fn run() -> anyhow::Result<()> {
    use anyhow::Context as _;

    let path = std::env::args().nth(1).with_context(|| {
        "usage: d3d11_player <video_file>\n  e.g. d3d11_player \"%TEMP%\\pixel1.mp4\""
    })?;
    if !std::path::Path::new(&path).exists() {
        anyhow::bail!("file not found: {path:?}");
    }

    let event_loop =
        winit::event_loop::EventLoop::new().context("EventLoop::new (no Win32 event loop?)")?;
    // The window is created in `resumed` (winit 0.30 suspend/resume
    // lifecycle, same as the `d3d11_window` harness).
    let mut app = Player::new(path);
    event_loop.run_app(&mut app).map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(())
}

#[cfg(windows)]
struct Player {
    path: String,
    ctx: Option<EngineHandle>,
    window: Option<winit::window::Window>,
    presented: u64,
    eof: bool,
}

#[cfg(windows)]
impl Player {
    fn new(path: String) -> Self {
        Self {
            path,
            ctx: None,
            window: None,
            presented: 0,
            eof: false,
        }
    }

    /// Create the window, the engine, and start playback. Runs once from
    /// `resumed`; any failure exits the loop loudly (a windowless or
    /// engineless run would fake green evidence).
    fn init(
        &mut self,
        event_loop: &winit::event_loop::ActiveEventLoop,
    ) -> anyhow::Result<()> {
        use anyhow::Context as _;

        let window = event_loop.create_window(
            winit::window::Window::default_attributes()
                .with_title(format!("avio player — {}", self.path))
                .with_inner_size(winit::dpi::PhysicalSize::new(1280u32, 720u32)),
        )?;
        let size = window.inner_size();

        // SAFETY: `engine_create(D3D11, NULL)` creates the engine-owned
        // shared device (`VIDEO_SUPPORT|BGRA_SUPPORT`); documented extern.
        let raw = unsafe {
            engine_ffi::engine_create(engine_ffi::EngineBackend::D3D11, std::ptr::null_mut())
        };
        if raw.is_null() {
            anyhow::bail!("engine_create failed: {}", last_error(std::ptr::null()));
        }

        // Mode-B borrow (`present/src/window.rs`): winit owns the window,
        // the engine only ever sees the plain `HWND` + size.
        let borrowed =
            engine_present::BorrowedWindow::from_toolkit(&window, size.width, size.height)
                .context("BorrowedWindow::from_toolkit")?;
        let hwnd = borrowed.expect_hwnd_ptr().context("expect_hwnd_ptr")?;
        // SAFETY: `hwnd` is a live window owned above; size matches it.
        check(
            unsafe { engine_ffi::engine_d3d11_attach_window(raw, hwnd, size.width, size.height) },
            raw,
            "engine_d3d11_attach_window",
        )?;
        let c_path = std::ffi::CString::new(self.path.clone())
            .with_context(|| format!("file path is not NUL-safe: {:?}", self.path))?;
        // SAFETY: `c_path` is a live NUL-terminated string.
        check(
            unsafe { engine_ffi::engine_load_file(raw, c_path.as_ptr()) },
            raw,
            "engine_load_file",
        )?;
        // SAFETY: file is loaded.
        check(unsafe { engine_ffi::engine_play(raw) }, raw, "engine_play")?;
        tracing::info!(path = %self.path, "playing");

        self.window = Some(window);
        self.ctx = Some(EngineHandle(raw));
        Ok(())
    }

    fn ctx(&self) -> Option<*mut engine_ffi::EngineCtx> {
        self.ctx.as_ref().map(|h| h.0)
    }

    /// Poll the event bus without blocking; `true` means "quit now".
    fn drain_events(&self, event_loop: &winit::event_loop::ActiveEventLoop) -> bool {
        let Some(ctx) = self.ctx() else { return false };
        for _ in 0..32 {
            let mut ev = std::mem::MaybeUninit::<engine_ffi::EngineEvent>::uninit();
            // SAFETY: `out` points at live uninit stack memory; 0.0 polls.
            let rc = unsafe { engine_ffi::engine_wait_event(ctx, ev.as_mut_ptr(), 0.0) };
            if rc != 1 {
                return false;
            }
            // SAFETY: rc == 1 means the engine initialized `out`.
            let kind = unsafe { ev.assume_init_ref() }.event_type;
            match kind {
                ev::END_OF_FILE => {
                    tracing::info!("end of file — quitting");
                    event_loop.exit();
                    return true;
                }
                ev::ERROR => {
                    tracing::error!(err = %last_error(ctx as *const _), "engine error event");
                    event_loop.exit();
                    return true;
                }
                _ => {}
            }
        }
        false
    }

    fn present_one(&mut self, event_loop: &winit::event_loop::ActiveEventLoop) {
        let Some(ctx) = self.ctx() else { return };
        // SAFETY: engine-owned context, called on the owning thread.
        let frame = unsafe { engine_ffi::engine_acquire_frame(ctx) };
        if frame.is_null() {
            return; // Nothing decoded yet — try again next redraw.
        }
        // SAFETY: live acquired frame; borrowed by present, released below.
        let rc = unsafe { engine_ffi::engine_d3d11_present_frame(ctx, frame) };
        // SAFETY: exactly-once release of a live frame.
        unsafe { engine_ffi::engine_release_frame(ctx, frame) };
        if rc != 0 {
            tracing::error!(err = %last_error(ctx as *const _), "present failed");
            event_loop.exit();
            return;
        }
        self.presented += 1;
        if self.presented % 120 == 0 {
            // SAFETY: position query on a live context.
            let pos = unsafe { engine_ffi::engine_position(ctx as *const _) };
            tracing::info!(presented = self.presented, position = pos, "playing");
        }
    }

    fn toggle_pause(&mut self) {
        let Some(ctx) = self.ctx() else { return };
        // SAFETY: state query on a live context.
        let state = unsafe { engine_ffi::engine_state(ctx as *const _) };
        // SAFETY: transport calls on a live loaded context.
        let rc = unsafe {
            if state == ev::STATE_PAUSED {
                engine_ffi::engine_play(ctx)
            } else {
                engine_ffi::engine_pause(ctx)
            }
        };
        if rc != 0 {
            tracing::error!(err = %last_error(ctx as *const _), "pause/resume failed");
        }
    }

    fn seek_by(&mut self, delta: f64) {
        let Some(ctx) = self.ctx() else { return };
        // SAFETY: live context; seeks clamp to `[0, duration]` engine-side.
        let pos = unsafe { engine_ffi::engine_position(ctx as *const _) };
        if pos < 0.0 {
            return;
        }
        // SAFETY: same contract as above.
        let rc = unsafe { engine_ffi::engine_seek(ctx, pos + delta) };
        if rc != 0 {
            tracing::error!(err = %last_error(ctx as *const _), "seek failed");
        } else {
            tracing::info!(from = pos, to = pos + delta, "seek");
        }
    }
}

#[cfg(windows)]
impl winit::application::ApplicationHandler for Player {
    fn resumed(&mut self, event_loop: &winit::event_loop::ActiveEventLoop) {
        // `resumed` may fire redundantly; init once (winit docs on the
        // suspend/resume lifecycle).
        if self.window.is_some() {
            return;
        }
        if let Err(e) = self.init(event_loop) {
            eprintln!("d3d11_player init failed: {e:#}");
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

        let wid = match &self.window {
            Some(w) => w.id(),
            None => return,
        };
        if wid != window_id {
            return;
        }
        match event {
            WindowEvent::CloseRequested => {
                tracing::info!(presented = self.presented, "window closed");
                event_loop.exit();
            }
            WindowEvent::Resized(size) => {
                let (Some(window), Some(ctx)) = (&self.window, self.ctx()) else {
                    return;
                };
                // Re-attach recreates the swapchain at the new size
                // (`create_or_resize`); the converter rebuilds on drift.
                let borrowed = match engine_present::BorrowedWindow::from_toolkit(
                    window,
                    size.width,
                    size.height,
                ) {
                    Ok(b) => b,
                    Err(e) => {
                        tracing::error!(err = %e, "resize borrow failed");
                        event_loop.exit();
                        return;
                    }
                };
                let hwnd = match borrowed.expect_hwnd_ptr() {
                    Ok(h) => h,
                    Err(e) => {
                        tracing::error!(err = %e, "resize hwnd failed");
                        event_loop.exit();
                        return;
                    }
                };
                // SAFETY: live window + engine-owned context, as at startup.
                let rc = unsafe {
                    engine_ffi::engine_d3d11_attach_window(ctx, hwnd, size.width, size.height)
                };
                if rc != 0 {
                    tracing::error!(err = %last_error(ctx as *const _), "re-attach on resize failed");
                    event_loop.exit();
                }
            }
            WindowEvent::KeyboardInput {
                event:
                    winit::event::KeyEvent {
                        logical_key,
                        state: winit::event::ElementState::Pressed,
                        ..
                    },
                ..
            } => {
                use winit::keyboard::{Key, NamedKey};
                match logical_key {
                    Key::Named(NamedKey::Space) => self.toggle_pause(),
                    Key::Named(NamedKey::ArrowLeft) => self.seek_by(-5.0),
                    Key::Named(NamedKey::ArrowRight) => self.seek_by(5.0),
                    Key::Named(NamedKey::Escape) => event_loop.exit(),
                    _ => {}
                }
            }
            WindowEvent::RedrawRequested => {
                if self.eof || self.drain_events(event_loop) {
                    self.eof = true;
                    return;
                }
                self.present_one(event_loop);
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
            }
            _ => {}
        }
    }
}
