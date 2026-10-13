# Audio Backend Design — WASAPI / CoreAudio / PipeWire-PulseAudio

Decision-tree design doc for the audio pipeline, per master-plan §8 ("decide this
alongside the video architecture, not after"). Implementation is Phase 5 and
hardware-gated; this doc fixes the architecture and the ABI surface now so the
video work never assumes a silent world.

Reference: `../mpv/` is the authoritative model throughout.

---

## 1. Guiding principle (same as video)

Expose *real* backends, not a lowest common denominator. Video deliberately
keeps a real `VulkanDevice`/DMA-BUF path rather than a fake portable one; audio
does the same: each platform gets its native backend, and the C ABI exposes
what the backend actually is, not a fictional universal one. There is no
"portable audio" widget.

## 2. The mpv model: `struct ao_driver`

mpv abstracts every audio device behind one vtable
(`../mpv/audio/out/internal.h:130-199`):

| callback        | semantics                                                                                  |
|-----------------|--------------------------------------------------------------------------------------------|
| `init`          | open device; negotiate format/channels/samplerate, updating `ao` fields on fallback        |
| `control`       | device queries/commands (`aocontrol` enum: volume, mute, stream title — no delay/device-list members)               |
| `uninit`        | close device                                                                               |
| `reset`         | stop playback, clear buffers, return to post-`init` state                                  |
| `set_pause`     | pause state (push AOs may refuse and let the core emulate via `reset`)                     |
| `start`         | begin playback of queued data; must set `mp_pcm_state.playing`                             |
| `write`         | queue new samples (push AOs; ≤ `free_samples`; must NOT start playback)                    |
| `get_state`     | return free space / playing / delay as `mp_pcm_state`                                      |
| `list_devs`     | enumerate devices (hotplug: `hotplug_init`/`hotplug_uninit` + `ao_hotplug_event`)          |

Two consumption models exist:
- **pull-based** (CoreAudio AUHAL, ALSA in pull mode, WASAPI event-driven is push): the device
  calls back for data; `reset`/`set_pause`/`start` manage the callback.
- **push-based** (PulseAudio, PipeWire, WASAPI shared mode via `IAudioClient` buffers): the
  player queues data with `write` and the driver reports free space via `get_state`.

The engine should mirror this exact shape: one `AudioBackend` trait, two kinds
of feed (pull/`on_audio_ready` and push/`write`), and a small `audio`-specific
state (`playing`, `free_samples`, `delay`) refreshed on every poll, because the
A/V clock (`MediaClock`) must be corrected by the device delay — same role
`get_playback_time` + `ao_get_delay` plays in mpv.

## 3. Decision tree per platform

```
Linux  ── modern desktop ── PipeWire ──────────────────────────────┐
        └─ X11/Wayland legacy   ── PulseAudio (via libpulse, thin) ┤
        └─ headless / CI        ── null backend (ao_null analog)    ┘
Windows ── shared-mode WASAPI (IAudioClient, event-driven)          → primary
        └─ exclusive-mode WASAPI (exact, low-latency; mpv `share_mode`+`opt_exclusive` in `ao_wasapi.c`)
macOS   ── CoreAudio AUHAL (pull callback)                          → primary
        └─ CoreAudio default device via AudioQueue (fallback)
```

Rules:
- **Linux:** PipeWire is the default; PulseAudio is a thin compat backend and
  only if the runtime is actually PulseAudio. Null backend exists for headless
  runs and matches the video "no device" path. mpv `ao_pipewire.c` / `ao_pulse.c`.
- **Windows:** shared-mode WASAPI first (compositor-friendly, like D3D11 video);
  exclusive mode is an opt-in low-latency path (mpv `ao_wasapi.c` +
  `ao_coreaudio_exclusive.c` analog). D3D12 video maps to shared-mode timing.
- **macOS:** AUHAL pull callback is primary (mpv `ao_audiounit.m`); it pairs
  with the Metal/IOSurface video path's display link timing.

**Interim (2026-10):** `cpal` as the first audible backend on all three OSes —
a unifying abstraction accepted temporarily for speed (today we ship silence
via `NullBackend`); native backends per the tree above follow. `rubato` covers
resampling when device rate ≠ source rate (mandatory, not optional).
`rodio`/`kira` are rejected (we own the `AudioBackend` trait). Binding
rationale: `04-decisions.md` (2026-10 ecosystem entry).

## 4. Audio clock / A/V sync contract

- `MediaClock` is the master; audio must *follow* video (video is the primary
  presentation surface). mpv defaults video-first and corrects audio.
- Every backend exposes a **delay** (samples in device + on the wire) — mpv
  `ao_get_delay` — so the video clock can be slaved if audio takes over (e.g.
  music-only playback, or when the user forces `--audio-first`).
- Pull backends deliver PTS-tagged frames in the callback; push backends get
  `write(frame, pts)` and must buffer by PTS, not wall time.
- Seek = `reset()` (clear device buffers) + `MediaClock.seek(target)`, exactly
  the pairing already used for video (`mp_seek` → `clear_audio_output_buffers`,
  `playloop.c:420-422`).

## 5. ABI additions (sketch — do not implement yet)

The C ABI gets a mirror of the frame path, versioned under the same
`ENGINE_API_VERSION`:

- `engine_audio_device_list(ctx)` → array of `{id, name, default}` (mpv
  `ao_device_list` / `list_devs`).
- `engine_audio_configure(ctx, samplerate, channels, sample_format)` →
  negotiated format echoed back (mpv `init` negotiation semantics).
- `engine_audio_play/pause/seek` — thin wrappers over the existing commands
  that also drive `reset`/`set_pause`.
- `engine_audio_delay(ctx)` → seconds of buffered audio (for A/V sync tests).
- Events: `ENGINE_EVENT_AUDIO_DEVICE_CHANGED` (mpv `ao_hotplug_event`).

Like the frame handoff, these are designed for the C consumer to drive; no
callback-injection API is added unless a pull backend requires it, and then it
is explicit (an `on_audio_ready` poll, not a hidden thread).

## 6. Verification

- Backend-agnostic unit tests (negotiation math, delay→clock correction,
  PTS-buffer ordering) run headless — this is all the VM can do.
- Runtime validation is hardware-gated: null-backend playback in CI, then
  PulseAudio/PipeWire on a real desktop, WASAPI on Windows, AUHAL on macOS.

---

Decision made: **a single `AudioBackend` trait modeled on `struct ao_driver`, a
push/pull split, PTS-tagged frames, delay-exposing state, and a per-platform
native backend with a null fallback for headless runs.** Revisit only if a
platform's API forces a deviation (tracked in `docs/04-decisions.md`).
