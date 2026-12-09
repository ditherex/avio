# Interactive Windows D3D11 player

## Run on a Windows PC

Prerequisites: Windows 10 or newer, an x64 Visual Studio 2022 Developer
PowerShell with **Desktop development with C++** and a Windows SDK installed,
stable Rust MSVC (`rustup default stable-x86_64-pc-windows-msvc`), and a default
Windows audio output for files containing audio. Windows N editions need the
Media Feature Pack for Media Foundation decoding.

From the repository root on `feat/windows-d3d11-player`:

```powershell
cargo run --locked -p playback --example windows_player
# Or open a file immediately (quote paths with spaces):
cargo run --locked -p playback --example windows_player -- 'C:\Videos\my clip.mp4'
# D3D11 software renderer, useful for driver diagnosis:
cargo run --locked -p playback --example windows_player -- --warp 'C:\Videos\my clip.mp4'
# Optional optimized executable:
cargo build --locked --release -p playback --example windows_player
.\target\release\examples\windows_player.exe
```

With no path, the window opens a native Unicode Windows file dialog. Cancel
leaves the window open; use Open or drag a file from Explorer to try again.
The dialog accepts any file path, but **decoding is limited to the installed
readers**: baseline Media Foundation H.264/AAC MP4, PCM WAV and Y4M. Other
containers/codecs are not promised. Unsupported/corrupt files produce an error
in the title and terminal; Open remains available. Missing audio endpoints
are errors, not a silent switch to video-only playback.

## Controls

Focus the video window; terminal input is not used. The native menu exposes
Open, Reload, Play/Pause, Mute, Fullscreen, and Quit. The title shows the file,
state, elapsed/total seconds, volume and mute state.

| Input | Action |
| --- | --- |
| O / Open menu | Native file picker; cancel preserves the previous playback mode |
| Explorer drop | Replace the input with the first dropped file |
| R / Reload menu | Reopen the last successfully opened path from the beginning |
| Space / Play/Pause menu | Pause/resume; after EOF, reopen from the beginning |
| Left / Right | Seek backward/forward five seconds, clamped to a known duration |
| Home | Seek to zero; reopen after EOF |
| Click anywhere in the picture | Seek proportionally across a known duration |
| Up / Down / mouse wheel | Linear volume ±5% per step/notch, bounded to 0–100% |
| M / Mute menu | Toggle mute without losing the saved volume |
| F / F11 / Fullscreen menu | Toggle borderless fullscreen on the nearest monitor |
| Q / Esc / Quit / window close button | Close input/audio and quit |

Window resize and minimize/restore also work while paused and after EOF.
Seeking while paused preserves pause and retains the old picture until
playback resumes. Unknown-duration inputs support relative seeks but not
proportional clicking. Volume and mute persist across reload/open; already
submitted WASAPI audio may retain the old gain for roughly the queued lead
(up to 250 ms plus the device's own buffering).

## Ownership and trade-offs

The host owns one `VideoOutput` independently of the `Player` session. It
polls input and redraw even with no file open, paused, or after EOF. The player
owns reader and WASAPI resources, and releases them at EOF as before. Opening
another file clears the old picture. Replaying explicitly opens a new session.
The example receives CPU-visible decoded video and presents it with D3D11;
it deliberately does not negotiate shared decoder surfaces. Existing registry
D3D11 zero-copy paths remain unchanged. This is SDR playback, not an HDR,
subtitle, playlist, network-streaming, or libmpv/libvlc-compatibility promise.
Native Win32 modal move/resize/menu loops may temporarily stall host polling.

No additional external crate or license exception is introduced. The example
uses existing windows 0.101.0 bindings with extra Win32 API feature flags.
All new platform code is original; Windows supplies the dialog and shell APIs.

## Verification

On the Linux worker, `cargo xtask check`, `cargo xtask test`,
`cargo xtask windows-check`, Windows-target clippy with `-D warnings`, and
`cargo deny --locked check licenses bans sources` pass. The tests exercise
public Player gain/mute APIs (including partial audio writes, seek, validation,
and reopen), plus a Windows-only WARP host-window test for input draining,
menu command forwarding, fullscreen restore, flush/re-present and resize.
The Windows-only test was cross-compiled here, **not executed on Windows**.
No physical D3D11 GPU, native dialog, Explorer drop, audible WASAPI output,
or complete interactive Windows run has been verified by this Linux worker.

Manual Windows acceptance: open an H.264/AAC MP4; hear audio; pause/resume;
seek both ways and Home; test volume/mute; resize and minimize/restore while
playing and paused; enter/leave fullscreen; open/cancel and drop a Unicode
path; reload; let EOF finish then Space to replay; open a corrupt file then
recover with Open; quit. Repeat a video-only Y4M with `--warp`. The hosted
Windows runner may lack an audio endpoint; that is not audible WASAPI proof.

