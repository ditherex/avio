# docs/27 — Embedder notice: texts to ship and source offer

Status: guidance for embedders. This file gives no legal advice. Embedders check with counsel before shipping.

## Scope

This notice covers apps that link the engine with FFmpeg. The engine stays MIT OR Apache-2.0. FFmpeg sets the combined result. See `docs/26-license-posture.md` for the audit.

## Closed path: LGPL-only FFmpeg over dynamic link

Ship these texts with the app:

- The engine license text (MIT or Apache-2.0, embedder choice).
- The LGPL license text covering the linked FFmpeg build.
- Copyright notices for FFmpeg and for the engine.
- A written offer for the FFmpeg source, worded as below.
- Build information that names the FFmpeg version and source.

Keep the FFmpeg libraries replaceable. The user must stay able to swap in a rebuilt FFmpeg. Static linking needs relinkable objects instead. That path costs more.

## Source offer wording

Place this offer next to the license texts:

```text
This app links FFmpeg libraries under the GNU Lesser General Public
License. The FFmpeg source for the exact build in this app is
available at <URL>. Mail a written request to <address> for a copy
on a durable medium. This offer stays valid for three years.
```

Fill in the URL and address before shipping. Point the URL at the exact source tree used in the build.

## Per-matrix guidance

| Engine | FFmpeg | Link | Guidance |
| --- | --- | --- | --- |
| MIT OR Apache-2.0 | LGPL-only | dynamic | Closed distribution stays possible. Ship the texts above. Keep FFmpeg replaceable. |
| MIT OR Apache-2.0 | LGPL-only | static | Closed distribution stays possible with relinkable objects. Ship the texts above. |
| MIT OR Apache-2.0 | GPL build | dynamic | The combined work falls under GPL. Open the app under GPL or swap the FFmpeg build. |
| MIT OR Apache-2.0 | GPL build | static | Same GPL result with tighter coupling. Open the app under GPL or swap the FFmpeg build. |

Run `scripts/check-ffmpeg-buildconf.sh` on the linked FFmpeg before release. The script prints CLEAN or TAINTED. Ship only on CLEAN.

## Store notes

Locked stores block library replacement. That breaks the LGPL replaceable-library rule. Check each target store before promising closed distribution. GPL apps faced store removal before.

## Patent note

Codec patents sit apart from copyright. See the patent note in `docs/26-license-posture.md`.
