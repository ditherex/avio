# Original C API

Build the library from the repository root with `cargo build -p media-capi`.
Include `include/media.h` and link against the resulting media library. A handle
belongs to its creating thread. The host calls `media_poll` regularly to advance
the session and, on Windows, process window events. File paths use UTF-8.
On Linux, the registry reads the portable WAVE and YUV4MPEG2 formats in headless
mode. On Windows, it also registers the Media Foundation reader and offers
D3D11 WARP window output and WASAPI audio. Use the window mode on machines
without an audio endpoint. The poll results report audio block delivery when
there is no audio device attached to the player.

## Threads, events and properties

Each open session decodes on a library-owned worker thread that is joined by
`media_close`, the next `media_open`, the end of playback, a failure, and
`media_destroy`. All API calls still happen on the creating thread.

`media_next_event` drains a bounded queue (the 64 newest events) of
`MEDIA_EVENT_FILE_LOADED`, `MEDIA_EVENT_STATE_CHANGED`,
`MEDIA_EVENT_SEEK_COMPLETED`, `MEDIA_EVENT_END_OF_FILE` and
`MEDIA_EVENT_ERROR`; an empty queue reports `MEDIA_EVENT_NONE`. For an error
event, `media_last_error` holds the event's message until the next call.

Volume (`0..=1`), mute and speed (`0.25..=4`) have `media_set_*` and
`media_get_*` accessors and persist across opens. With an audio device, the
pitch follows the speed. `media_get_state`, `media_get_position`,
`media_get_duration` and `media_get_media_info` (selected video and audio track
formats and duration) copy values into caller storage. Media information stays
available after the end or a failure until `media_close`.

`cargo test -p media-capi` builds the library, compiles
`crates/media-capi/tests/player_api.c` against `include/media.h`, and runs it
with the headless fixtures (clang on Linux and macOS, `cl` on Windows).

## Regenerating the header

Use standalone cbindgen 0.29.4 (MPL-2.0). It runs as a development tool outside
the workspace dependency graph. The manifest and distributed library contain
no cbindgen dependency.

```text
cargo install cbindgen --version 0.29.4 --locked
cbindgen --config crates/media-capi/cbindgen.toml --output include/media.h crates/media-capi/src/lib.rs
```

## Running the C integration program

On Linux, from the repository root:

```sh
cargo build --locked -p media-capi
cc -std=c11 -Wall -Wextra -Werror -Iinclude examples/play.c -Ltarget/debug -lmedia -o target/media-play
LD_LIBRARY_PATH=target/debug target/media-play headless audio tests/fixtures/pcm.wav
LD_LIBRARY_PATH=target/debug target/media-play headless video tests/fixtures/planar.y4m
```

On Windows, from a Visual Studio developer command prompt:

```bat
cargo build --locked -p media-capi
cl /nologo /std:c11 /W4 /WX /Iinclude examples\play.c /Fo:target\ /Fe:target\debug\media-play.exe /link target\debug\media.dll.lib
target\debug\media-play.exe window video tests\fixtures\sample.mp4
```

## Safety audit

This crate translates C pointers to temporary Rust borrows or transfers an
owning allocation. Each call documents its pointer alignment, initialization,
aliasing, lifetime and creating-thread requirements. Allocation and release
stay in Rust. Poll results are copied into caller-owned storage, and error
messages are copied without exporting a Rust allocation or borrowed pointer.
Player operations capture unwind panics and invalidate handles affected by an
internal panic. Destruction captures unwind panics too. A caller must honor
the pointer and thread contracts and use a library built with unwinding for
panic capture to apply.
