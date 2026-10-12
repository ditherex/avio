// build.rs for engine-render
//
// When the `libplacebo` feature is enabled:
//   1. Probe for `libplacebo` via pkg-config and emit link directives.
//   2. Probe for `libavutil` (FFmpeg) so the C shim can include
//      <libplacebo/utils/libav.h> which uses FFmpeg enum types.
//   3. Compile the C shim (engine_placebo_shim.c) via the `cc` crate and link it in.
//
// If libplacebo is not found the build fails with a clear message rather than
// producing a silent link failure.

fn main() {
    // ── libass (subtitle rasterization) ────────────────────────────────────
    //
    // The `libass` feature needs no C compilation (pure-Rust FFI in
    // `src/ass.rs`), only the link search path so the linker finds system
    // libass (vital on Nix, where it lives outside the default path).
    // Probe via pkg-config; when the probe misses, fall back to the default
    // search path and let the link step fail honestly instead of failing
    // `cargo check` (which never links).
    if std::env::var("CARGO_FEATURE_LIBASS").is_ok() {
        if pkg_config::probe_library("libass").is_err() {
            println!("cargo:rustc-link-lib=ass");
            println!(
                "cargo:warning=engine-render `libass` feature enabled but pkg-config \
                 found no libass; linking falls back to the default search path and \
                 will fail if system libass is absent"
            );
        }
    }

    if std::env::var("CARGO_FEATURE_LIBPLACEBO").is_err() {
        // Feature not enabled — nothing to do.
        return;
    }

    // ── 1. Probe libplacebo via pkg-config ────────────────────────────────
    let lib = match pkg_config::probe_library("libplacebo") {
        Ok(lib) => {
            // pkg-config emits cargo:rustc-link-lib/search for us.
            println!("cargo:rustc-cfg=has_libplacebo");
            lib
        }
        Err(e) => {
            eprintln!(
                "error: engine-render's `libplacebo` feature requires libplacebo \
                 to be installed.\n\
                 Install it with:\n\
                 \tnix-env -iA nixpkgs.libplacebo\n\
                 Original error: {e}"
            );
            std::process::exit(1);
        }
    };

    // ── 2. Locate Vulkan headers (needed by the C shim) ───────────────────
    let vulkan_include = pkg_config::probe_library("vulkan")
        .map(|v| v.include_paths.clone())
        .unwrap_or_default();

    // ── 3. Locate FFmpeg/libavutil headers ────────────────────────────────
    //
    // <libplacebo/utils/libav.h> includes <libavutil/frame.h> and
    // <libavutil/pixfmt.h> (for AVColorPrimaries, AVColorTransferCharacteristic,
    // AVColorSpace, AVColorRange, AVChromaLocation) and
    // <libavutil/mastering_display_metadata.h>.
    // We need these in the compiler's include path when building the C shim.
    let ffmpeg_include = pkg_config::probe_library("libavutil")
        .map(|v| v.include_paths.clone())
        .unwrap_or_default();

    // libav.h also uses avcodec / avformat types (e.g. pl_frame_from_avframe
    // takes AVFrame). Add those headers too so the static-inline functions in
    // libav.h can compile without errors.
    let avcodec_include = pkg_config::probe_library("libavcodec")
        .map(|v| v.include_paths.clone())
        .unwrap_or_default();
    let avformat_include = pkg_config::probe_library("libavformat")
        .map(|v| v.include_paths.clone())
        .unwrap_or_default();

    // ── 4. Compile the C shim ─────────────────────────────────────────────
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();

    let mut build = cc::Build::new();
    build
        .file(format!("{manifest_dir}/src/engine_placebo_shim.c"))
        // Include the shim's own header directory
        .include(format!("{manifest_dir}/include"))
        // libplacebo include dirs (from pkg-config)
        .includes(&lib.include_paths)
        // Vulkan include dirs
        .includes(&vulkan_include)
        // FFmpeg include dirs (needed by <libplacebo/utils/libav.h>)
        .includes(&ffmpeg_include)
        .includes(&avcodec_include)
        .includes(&avformat_include)
        .opt_level(2)
        .warnings(true)
        // Silence overly verbose warnings from pl_render_default_params
        // (it contains deprecated fields in 7.x; e.g. the deprecated
        // pl_color_space.sig_peak/sig_avg fields remain behind an #ifdef)
        .flag_if_supported("-Wno-deprecated-declarations")
        // libav.h declares large static inline functions; silence the
        // unused-function warning that fires when only some are called.
        .flag_if_supported("-Wno-unused-function");

    build.compile("engine_placebo_shim");

    // Re-run if the C sources change.
    println!(
        "cargo:rerun-if-changed={manifest_dir}/src/engine_placebo_shim.c"
    );
    println!(
        "cargo:rerun-if-changed={manifest_dir}/include/engine_placebo.h"
    );
}
