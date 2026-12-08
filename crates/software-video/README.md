# Software video presentation

Run the example from the repository root on Linux or Windows. It registers
only the software video renderer and defaults to the bundled Y4M fixture.

```sh
cargo run --locked -p playback --example software_video
cargo run --locked -p playback --example software_video -- path/to/video.y4m
```

Linux needs a working X11 `DISPLAY`, such as a native X server or XWayland,
with a TrueColor root visual. Windows uses GDI and also accepts H.264 MP4 files
through Media Foundation. The example uses no audio sink or GPU device.

To use the backend in a Rust application, add the `software-video` crate as a
dependency and register `software_video::VideoFactory::new(width, height, title)`
in the playback registry. Its renderer ID is `desktop.software`. The factory
creates a resizable window on the playback thread. It accepts CPU-visible
RGBA8, BGRA8, NV12, and YUV420p frames up to 8,192 pixels on either edge and
35,389,440 pixels in total. YUV conversion uses the frame's SDR matrix and
range. The renderer preserves the image aspect ratio with black bars and
redraws the last frame when the window is resized or exposed.

The X11 client uses `x11rb` and the GDI adapter uses `windows` bindings, both
of which are already used elsewhere in the workspace.
