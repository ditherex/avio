// build.rs for engine-interop
//
// On Linux with the `linux-vaapi-vulkan` feature, we need to link against
// `libva` and `libva-drm`.  The [link] attributes inside the va_ffi module
// handle the actual linking; this build script simply emits the pkg-config
// library search paths so the linker can find the libraries.

fn main() {
    #[cfg(target_os = "linux")]
    link_libva();
}

#[cfg(target_os = "linux")]
fn link_libva() {
    // Only emit link directives when the feature is active.
    if std::env::var("CARGO_FEATURE_LINUX_VAAPI_VULKAN").is_err() {
        return;
    }

    // Prefer pkg-config.
    if let Ok(lib) = pkg_config::probe_library("libva") {
        let _ = lib;
    } else {
        // Fallback: link by name and hope the linker finds them.
        println!("cargo:rustc-link-lib=va");
    }

    if let Ok(lib) = pkg_config::probe_library("libva-drm") {
        let _ = lib;
    } else {
        println!("cargo:rustc-link-lib=va-drm");
    }

    // Rerun if these env vars change (cross-compilation support).
    println!("cargo:rerun-if-env-changed=PKG_CONFIG_PATH");
    println!("cargo:rerun-if-env-changed=PKG_CONFIG_SYSROOT_DIR");
}
