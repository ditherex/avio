//! Play a local video in an X11 window using wgpu's Vulkan backend.

#[cfg(target_os = "linux")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    desktop::run()
}

#[cfg(not(target_os = "linux"))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    Err("this example requires Linux and an X11 display".into())
}

#[cfg(target_os = "linux")]
mod desktop {
    use std::{
        env,
        error::Error,
        path::{Path, PathBuf},
        sync::Arc,
        time::{Duration, Instant},
    };

    use playback::{PlaybackState, Player, PlayerBuilder};
    use wgpu_video::VideoFactory;
    use winit::{
        application::ApplicationHandler,
        dpi::PhysicalSize,
        event::{ElementState, WindowEvent},
        event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
        keyboard::{Key, NamedKey},
        platform::x11::EventLoopBuilderExtX11,
        window::{Window, WindowId},
    };

    pub fn run() -> Result<(), Box<dyn Error>> {
        let mut args = env::args_os().skip(1);
        let path = args.next().ok_or("usage: play_wgpu FILE")?;
        if args.next().is_some() {
            return Err("usage: play_wgpu FILE".into());
        }
        let event_loop = EventLoop::builder().with_x11().build()?;
        let mut app = App {
            path: path.into(),
            session: None,
            error: None,
        };
        event_loop.run_app(&mut app)?;
        app.error.map_or(Ok(()), Err)
    }

    struct App {
        path: PathBuf,
        session: Option<Session>,
        error: Option<Box<dyn Error>>,
    }

    impl App {
        fn finish(&mut self, event_loop: &ActiveEventLoop, result: Result<(), Box<dyn Error>>) {
            self.error = result.err();
            if let Some(mut session) = self.session.take()
                && let Err(error) = session.player.close()
                && self.error.is_none()
            {
                self.error = Some(error.into());
            }
            event_loop.exit();
        }
    }

    impl ApplicationHandler for App {
        fn resumed(&mut self, event_loop: &ActiveEventLoop) {
            if self.session.is_none() {
                match Session::open(event_loop, &self.path) {
                    Ok(session) => self.session = Some(session),
                    Err(error) => self.finish(event_loop, Err(error)),
                }
            }
        }

        fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
            let Some(session) = self
                .session
                .as_mut()
                .filter(|session| session.window.id() == id)
            else {
                return;
            };
            let result = match event {
                WindowEvent::CloseRequested => {
                    self.finish(event_loop, Ok(()));
                    return;
                }
                WindowEvent::Resized(size) => session.resize(size),
                WindowEvent::RedrawRequested => session.resize(session.window.inner_size()),
                WindowEvent::KeyboardInput { event, .. }
                    if event.state == ElementState::Pressed && !event.repeat =>
                {
                    match event.logical_key {
                        Key::Named(NamedKey::Escape) => {
                            self.finish(event_loop, Ok(()));
                            return;
                        }
                        Key::Named(NamedKey::Space) => session.toggle_pause(),
                        _ => Ok(()),
                    }
                }
                _ => Ok(()),
            };
            if let Err(error) = result {
                self.finish(event_loop, Err(error.into()));
            }
        }

        fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
            let Some(session) = self.session.as_mut() else {
                return;
            };
            match session.player.poll() {
                Ok(outcome) => {
                    session.frames += usize::from(outcome.video_presented);
                    if outcome.state == PlaybackState::Ended {
                        println!("closed after {} video frames", session.frames);
                        self.finish(event_loop, Ok(()));
                    } else {
                        event_loop.set_control_flow(ControlFlow::WaitUntil(
                            Instant::now() + Duration::from_millis(4),
                        ));
                    }
                }
                Err(error) => self.finish(event_loop, Err(error.into())),
            }
        }
    }

    struct Session {
        player: Player,
        window: Arc<Window>,
        frames: usize,
    }

    impl Session {
        fn open(event_loop: &ActiveEventLoop, path: &Path) -> Result<Self, Box<dyn Error>> {
            let window = Arc::new(
                event_loop.create_window(
                    Window::default_attributes()
                        .with_title("wgpu Video")
                        .with_inner_size(PhysicalSize::new(640, 360)),
                )?,
            );
            let size = window.inner_size();
            let mut builder = PlayerBuilder::headless();
            builder
                .registry()
                .register_renderer(Arc::new(VideoFactory::new(
                    Arc::clone(&window),
                    size.width,
                    size.height,
                )));
            let mut player = builder.build();
            player.open(path)?;
            let selected = player
                .selected()
                .and_then(|components| components.renderer.as_deref());
            if selected != Some(wgpu_video::RENDERER_ID) {
                return Err("the input must have a playable video track".into());
            }
            eprintln!("Selected renderer: {}", wgpu_video::RENDERER_ID);
            Ok(Self {
                player,
                window,
                frames: 0,
            })
        }

        fn resize(&mut self, size: PhysicalSize<u32>) -> playback::Result<()> {
            if size.width != 0 && size.height != 0 {
                self.player.resize(size.width, size.height)?;
            }
            Ok(())
        }

        fn toggle_pause(&mut self) -> playback::Result<()> {
            if self.player.state() == PlaybackState::Paused {
                self.player.resume()
            } else {
                self.player.pause()
            }
        }
    }
}
