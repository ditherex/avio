use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use engine_core::protocols::{split_scheme, ProtocolRegistry};
use engine_core::EngineError;
use once_cell::sync::Lazy;
use parking_lot::Mutex;

use crate::playback::{AudioDecodeSource, AudioDecoderSource};
use crate::support::redact_url;
use crate::EngineBackend;

// ── Tier-1 probing (docs/14-tier1-fallback-design.md §7) ─────────────────────

/// Decode tier in the Tier 0 → Tier 1 → Tier 2 probe order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum DecodeTier {
    /// Hardware decode plus zero-copy import.
    Tier0,
    /// Hardware decode plus readback upload (rides the Tier-0 vehicle,
    /// second-chanced per frame in `render_vaapi`).
    Tier1,
    /// Software decode plus upload.
    Tier2,
}

/// Codecs known to have no VAAPI profile on Linux (design §7 table).
/// Unknown names fall through to the full order.
fn vaapi_no_profile(codec: &str) -> bool {
    matches!(
        codec,
        "vp8" | "mpeg4" | "mpeg1video" | "mpeg2video" | "vc1" | "wmv3" | "theora"
    )
}

/// Trial plan for a codec. Codecs with no hardware profile go straight to
/// Tier 2 without a spurious warning (design §7 rule 3). Unknown codecs
/// keep the full order. Without the render stack only Tier 2 exists.
/// Tier plan for the engine backend.
///
/// This USED to be gated entirely on
/// `cfg(all(feature = "linux-vaapi-vulkan", feature = "libplacebo", target_os = "linux"))`,
/// so a non-Linux build got `&[DecodeTier::Tier2]` — software only — even when
/// the engine was created D3D11 on a box that hardware-decodes H.264. That
/// was SILENT: no error, just `hw=software`, because Tier 0 was never
/// attempted. Proved on the Intel HD 2500, where `ffmpeg -hwaccel d3d11va`
/// yields `nv12` yet the engine logged `decoder opened codec_id=27 hw=software`.
///
/// Deliberately keyed on the runtime `EngineBackend` value, never a bare
/// `cfg` — same reasoning as `hw_kind_for_backend`.
pub(crate) fn tier_plan_for_backend(backend: EngineBackend, codec: Option<&str>) -> &'static [DecodeTier] {
    // Windows + d3d11: D3D11VA is a real hardware tier.
    #[cfg(all(target_os = "windows", feature = "d3d11"))]
    let win_d3d11 = matches!(backend, EngineBackend::D3D11);
    #[cfg(not(all(target_os = "windows", feature = "d3d11")))]
    let win_d3d11 = false;

    // Linux + VAAPI + libplacebo: the historical full plan.
    #[cfg(all(
        feature = "linux-vaapi-vulkan",
        feature = "libplacebo",
        target_os = "linux"
    ))]
    let linux_vaapi = true;
    #[cfg(not(all(
        feature = "linux-vaapi-vulkan",
        feature = "libplacebo",
        target_os = "linux"
    )))]
    let linux_vaapi = false;

    if !(win_d3d11 || linux_vaapi) {
        return &[DecodeTier::Tier2];
    }
    match codec {
        Some(c) if vaapi_no_profile(c) => &[DecodeTier::Tier2],
        _ => &[DecodeTier::Tier0, DecodeTier::Tier1, DecodeTier::Tier2],
    }
}

/// Winning tier per codec name for the process lifetime (design §7 rule 1).
static TIER_CACHE: Lazy<Mutex<HashMap<String, DecodeTier>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));

/// Cached winning tier for `codec`, if a previous open recorded one.
pub(crate) fn cached_tier(codec: &str) -> Option<DecodeTier> {
    TIER_CACHE.lock().get(codec).copied()
}

/// Record the winning tier for `codec`.
pub(crate) fn record_tier(codec: &str, tier: DecodeTier) {
    TIER_CACHE.lock().insert(codec.to_owned(), tier);
}

/// Trial plan honouring the cache. A cached Tier 2 skips the hardware tiers
/// on the next open of the same codec (§10.4). A cached Tier 0 changes
/// nothing, so the full order still runs.
pub(crate) fn cached_trial_plan(backend: EngineBackend, codec: Option<&str>) -> Vec<DecodeTier> {
    if let Some(c) = codec {
        if cached_tier(c) == Some(DecodeTier::Tier2) {
            return vec![DecodeTier::Tier2];
        }
    }
    tier_plan_for_backend(backend, codec).to_vec()
}

/// Warning for a won tier. Tier 0 and Tier 1 stay silent: Tier 1 rides the
/// hardware decoder, and its per-frame fallbacks log at debug level only
/// (§10.5, no new warning state). Tier 2 warns only when a hardware tier
/// was attempted first; a direct Tier 2 (no-profile codec, cached tier,
/// stub build) emits nothing.
pub(crate) fn tier_fallback_warning(won: DecodeTier, hw_attempted: bool) -> Option<String> {
    let stack = cfg!(all(
        feature = "linux-vaapi-vulkan",
        feature = "libplacebo",
        target_os = "linux"
    ));
    match (won, hw_attempted, stack) {
        (DecodeTier::Tier2, true, true) => {
            Some("VAAPI decode unavailable; using software decode".to_owned())
        }
        _ => None,
    }
}

/// First video stream codec name of an opened decoder (cache key).
fn video_codec_of(dec: &engine_decode::VideoDecoder) -> Option<String> {
    dec.streams()
        .iter()
        .find(|s| s.is_video)
        .and_then(|s| s.codec_name.clone())
}

/// Metadata-only codec pre-probe: container open, no hardware device.
/// Fail-open: any failure yields `None` and the full order runs.
#[cfg(all(
    feature = "linux-vaapi-vulkan",
    feature = "libplacebo",
    target_os = "linux"
))]
fn probe_video_codec_name(path: &str, interrupt: Arc<AtomicBool>) -> Option<String> {
    let demuxer =
        engine_decode::demux::Demuxer::open(path, engine_decode::HwAccelKind::Software, interrupt)
            .ok()?;
    demuxer
        .streams()
        .iter()
        .find(|s| s.is_video)
        .and_then(|s| s.codec_name.clone())
}

/// Drive a trial plan in order; the first success wins (§10.4). The caller
/// supplies one `attempt` closure per tier, so scripted mock openers test
/// this exact sequencing with no FFmpeg. Tier 1 has no decoder vehicle of
/// its own: production reaches it only when Tier 0 failed, and without a
/// hardware decoder there is no readback source, so the production Tier-1
/// attempt reports no vehicle and the plan falls through to Tier 2.
pub(crate) fn execute_tier_plan<T, E>(
    plan: &[DecodeTier],
    mut attempt: impl FnMut(DecodeTier) -> Result<T, E>,
) -> Result<(T, DecodeTier), E> {
    let mut last_err: Option<E> = None;
    for &tier in plan {
        match attempt(tier) {
            Ok(value) => return Ok((value, tier)),
            Err(e) => {
                tracing::debug!(?tier, "decode tier trial failed");
                last_err = Some(e);
            }
        }
    }
    Err(last_err.expect("tier trial plan is never empty"))
}

/// Open a video decoder for `path`, preferring VA-API and falling back to
/// software decode (mpv `--hwdec=auto` style). Returns the decoder, the active
/// hw kind, and an optional warning to surface as a `Warning` event.
/// Map the engine backend to the FFmpeg hardware-accel kind it can actually
/// use on this build.
///
/// The Tier0/Tier1 sites in `open_video_decoder` used to hardcode
/// `HwAccelKind::Vaapi`. That is correct on Linux/VAAPI and wrong everywhere
/// else: on Windows it made FFmpeg try `AV_HWDEVICE_TYPE_VAAPI`, which does
/// not exist there, so Tier 0 failed, Tier 1 had no vehicle, and Tier 2 opened
/// SOFTWARE. The observable symptom was a SILENT software fallback, not an
/// error - `decoder opened codec_id=27 hw=software` on an H.264 file this box
/// hardware-decodes (proved independently by `ffmpeg -hwaccel d3d11va`
/// producing `nv12`).
///
/// Deliberately keyed on the runtime `EngineBackend` value, never a `cfg`: a
/// `cfg` would bake the answer in at compile time and re-break the moment a
/// second backend ships in one binary.
fn hw_kind_for_backend(backend: EngineBackend) -> engine_decode::HwAccelKind {
    // Windows: the D3D11VA arm exists. decode/hw_accel.rs maps it to
    // AV_HWDEVICE_TYPE_D3D11VA and the get_format arm is `get_format_d3d11`.
    #[cfg(all(target_os = "windows", feature = "d3d11"))]
    if let EngineBackend::D3D11 = backend {
        return engine_decode::HwAccelKind::D3d11va;
    }
    // Everything else keeps the historical VAAPI vehicle, which is what the
    // tier plan was written against. A build with no VAAPI arm still gets
    // Vaapi here and fails closed into Tier 2, exactly as before this change -
    // this fix must not alter Linux behaviour.
    engine_decode::HwAccelKind::Vaapi
}

pub(crate) fn open_video_decoder(
    path: &str,
    interrupt: Arc<AtomicBool>,
    protocols: &ProtocolRegistry,
    backend: EngineBackend,
    native_device: Option<*mut std::ffi::c_void>,
) -> Result<
    (
        engine_decode::VideoDecoder,
        engine_decode::HwAccelKind,
        Option<String>,
    ),
    EngineError,
> {
    use engine_decode::{HwAccelKind, VideoDecoder};

    let hw_kind = hw_kind_for_backend(backend);

    // S12b: a registered custom scheme routes through the handler's bytes
    // (decode-thread callbacks) instead of the file path. The handler gets
    // the FULL URL (prefix included, mpv `stream_cb.h:208-215` parity); the
    // demuxer and every error/log surface get the REDACTED form (S12b
    // security rule — no userinfo/query credentials past this point).
    if let Ok((scheme, _)) = split_scheme(path) {
        if protocols.contains(scheme) {
            // Fresh stream per attempt (a failed VAAPI open drops its
            // source with it — close-then-reopen, like mpv).
            let open_source = || {
                protocols.open(path).map_err(|e| EngineError::DecodeError {
                    code: -1,
                    msg: format!(
                        "custom protocol '{scheme}' refused '{}': {e}",
                        redact_url(path)
                    ),
                })
            };
            let display = redact_url(path);
            // Tier trials in T0 → T1 → T2 order. No pre-probe here: each
            // probe would cost a handler open (often a network handshake),
            // so the codec stays unknown and the full order runs. Wins still
            // record into the shared per-codec cache for file opens.
            let plan = cached_trial_plan(backend, None);
            let hw_attempted = plan
                .iter()
                .any(|t| matches!(t, DecodeTier::Tier0 | DecodeTier::Tier1));
            let (dec, tier) = execute_tier_plan(&plan, |tier| match tier {
                DecodeTier::Tier0 => {
                    #[cfg(all(
                        feature = "linux-vaapi-vulkan",
                        feature = "libplacebo",
                        target_os = "linux"
                    ))]
                    {
                        match open_source().and_then(|source| {
                            VideoDecoder::open_custom_with_native_device(
                                &display,
                                source,
                                hw_kind,
                                None,
                                native_device,
                                Arc::clone(&interrupt),
                            )
                            .map_err(EngineError::from)
                        }) {
                            Ok(dec) => Ok(dec),
                            Err(e) => {
                                tracing::warn!(
                                    "hardware accel unavailable for '{}'; falling back to software decode ({e})",
                                    redact_url(path),
                                );
                                Err(e)
                            }
                        }
                    }
                    #[cfg(not(all(
                        feature = "linux-vaapi-vulkan",
                        feature = "libplacebo",
                        target_os = "linux"
                    )))]
                    {
                        Err(EngineError::DecodeError {
                            code: -1,
                            msg: "VAAPI custom-protocol decode needs the render stack".into(),
                        })
                    }
                }
                DecodeTier::Tier1 => Err(EngineError::DecodeError {
                    code: -1,
                    msg: "no hardware decoder vehicle for Tier-1 readback".into(),
                }),
                DecodeTier::Tier2 => open_source().and_then(|source| {
                    VideoDecoder::open_custom(
                        &display,
                        source,
                        HwAccelKind::Software,
                        None,
                        Arc::clone(&interrupt),
                    )
                    .map_err(EngineError::from)
                }),
            })?;
            if let Some(codec) = video_codec_of(&dec) {
                record_tier(&codec, tier);
            }
            let kind = match tier {
                DecodeTier::Tier0 | DecodeTier::Tier1 => hw_kind,
                DecodeTier::Tier2 => HwAccelKind::Software,
            };
            return Ok((dec, kind, tier_fallback_warning(tier, hw_attempted)));
        }
    }

    // Metadata-only pre-probe feeds the per-codec plan (fail-open keeps the
    // full order). Only where the render stack exists — elsewhere Tier 2 is
    // the whole plan and a probe open would buy nothing.
    #[cfg(all(
        feature = "linux-vaapi-vulkan",
        feature = "libplacebo",
        target_os = "linux"
    ))]
    let probed_codec: Option<String> = probe_video_codec_name(path, Arc::clone(&interrupt));
    #[cfg(not(all(
        feature = "linux-vaapi-vulkan",
        feature = "libplacebo",
        target_os = "linux"
    )))]
    let probed_codec: Option<String> = None;
    let plan = cached_trial_plan(backend, probed_codec.as_deref());
    let hw_attempted = plan
        .iter()
        .any(|t| matches!(t, DecodeTier::Tier0 | DecodeTier::Tier1));
    let (dec, tier) = execute_tier_plan(&plan, |tier| match tier {
        DecodeTier::Tier0 => match VideoDecoder::open_with_native_device(
            path,
            hw_kind,
            None,
            native_device,
            Arc::clone(&interrupt),
        ) {
            Ok(dec) => Ok(dec),
            Err(e) => {
                tracing::warn!(path, error = %e, "hardware accel unavailable; falling back to software decode");
                Err(EngineError::from(e))
            }
        },
        // Tier 1 rides the Tier-0 vehicle: this trial runs only when Tier 0
        // failed, and without a hardware decoder there is no readback
        // source — fall through to Tier 2.
        DecodeTier::Tier1 => Err(EngineError::DecodeError {
            code: -1,
            msg: "no hardware decoder vehicle for Tier-1 readback".into(),
        }),
        DecodeTier::Tier2 => {
            VideoDecoder::open(path, HwAccelKind::Software, None, Arc::clone(&interrupt))
                .map_err(EngineError::from)
        }
    })?;
    if let Some(codec) = video_codec_of(&dec) {
        record_tier(&codec, tier);
    }
    let kind = match tier {
        DecodeTier::Tier0 | DecodeTier::Tier1 => hw_kind,
        DecodeTier::Tier2 => HwAccelKind::Software,
    };
    Ok((dec, kind, tier_fallback_warning(tier, hw_attempted)))
}

/// Best-effort audio pump opener (no FFI, no C strings).
///
/// Opens the file's first audio stream and selects the default backend
/// ([`engine_audio::open_default_backend`]: audible `cpal` where the build
/// and the box allow, else the headless null backend). Returns `None` when
/// there is no audio to pump — no audio stream, custom-protocol URL, stub
/// (no-ffmpeg) build, or any open failure — and the session simply stays
/// video-only. Audio must never break video.
///
/// The pump is driven from the session's existing decode thread (docs/04
/// S10 — no new threads); see `ffi/src/playback.rs` (`service_audio`).
pub(crate) fn open_audio_pump(
    path: &str,
    interrupt: Arc<AtomicBool>,
    clock: Arc<engine_core::MediaClock>,
) -> Option<(
    Box<dyn AudioDecodeSource + Send>,
    engine_audio::AudioPump,
)> {
    let decoder = match engine_decode::AudioDecoder::open(path, interrupt) {
        Ok(dec) => dec,
        Err(e) => {
            tracing::debug!(path, error = %e, "no audio pump for this load");
            return None;
        }
    };
    let backend = engine_audio::open_default_backend();
    tracing::info!(path, backend = backend.name(), "audio pump wired");
    Some((
        Box::new(AudioDecoderSource(decoder)),
        engine_audio::AudioPump::new(backend, clock),
    ))
}
