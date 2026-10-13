//! xtask — build tooling for the media engine.
//!
//! Run from the `engine/` directory with `cargo xtask <command>`.
//!
//! Commands
//! ────────
//! gen-header     Regenerate ffi/include/engine.h from the Rust source via cbindgen.
//! check-header   Verify the checked-in header matches what cbindgen would produce.
//! ci-matrix      Print the cargo feature matrix for CI (JSON to stdout).

use std::path::{Path, PathBuf};

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first().map(String::as_str).unwrap_or("help");

    let workspace_root = workspace_root();

    match cmd {
        "gen-header" => gen_header(&workspace_root),
        "check-header" => check_header(&workspace_root),
        "ci-matrix" => ci_matrix(),
        _ => {
            eprintln!("Usage: cargo xtask <gen-header | check-header | ci-matrix>");
            Ok(())
        }
    }
}

/// Locate the `engine/` workspace root by walking up from the xtask binary.
fn workspace_root() -> PathBuf {
    // When run via `cargo xtask` the CWD is the workspace root.
    std::env::current_dir().expect("cannot determine working directory")
}

// ── gen-header ───────────────────────────────────────────────────────────────

fn gen_header(root: &Path) -> anyhow::Result<()> {
    let ffi_crate = root.join("ffi");
    let header_out = root.join("ffi/include/engine.h");

    println!("Generating {} …", header_out.display());

    let config = cbindgen::Config::from_file(root.join("cbindgen.toml"))
        .expect("failed to parse cbindgen.toml");

    cbindgen::Builder::new()
        .with_crate(&ffi_crate)
        .with_config(config)
        .generate()
        .expect("cbindgen failed")
        .write_to_file(&header_out);

    println!("Done → {}", header_out.display());
    Ok(())
}

// ── check-header ─────────────────────────────────────────────────────────────

fn check_header(root: &Path) -> anyhow::Result<()> {
    let ffi_crate = root.join("ffi");
    let header_path = root.join("ffi/include/engine.h");

    let config = cbindgen::Config::from_file(root.join("cbindgen.toml"))
        .expect("failed to parse cbindgen.toml");

    let generated = cbindgen::Builder::new()
        .with_crate(&ffi_crate)
        .with_config(config)
        .generate()
        .expect("cbindgen failed");

    let mut generated_bytes: Vec<u8> = Vec::new();
    generated.write(&mut generated_bytes);

    let on_disk = std::fs::read(&header_path)
        .unwrap_or_else(|_| panic!("header not found at {}", header_path.display()));

    if generated_bytes != on_disk {
        anyhow::bail!("engine.h is out of date. Run `cargo xtask gen-header` to regenerate it.");
    }

    println!("engine.h is up to date ✓");
    Ok(())
}

// ── ci-matrix ────────────────────────────────────────────────────────────────

fn ci_matrix() -> anyhow::Result<()> {
    // Emit a JSON array of build configurations for the CI pipeline.
    // Each entry corresponds to one `cargo build` invocation.
    let matrix = serde_json_lite(&[
        (
            "Linux / Vulkan + VA-API",
            "linux-vaapi-vulkan,linux-nvdec-vulkan,libplacebo",
        ),
        ("macOS / Metal + VideoToolbox", "macos-videotoolbox-metal"),
        ("Windows / D3D11VA + D3D native", "windows-d3d11va-d3d"),
        ("Windows / D3D11VA + Vulkan", "windows-d3d11va-vulkan"),
        ("Stub (no features)", ""),
    ]);

    println!("{matrix}");
    Ok(())
}

fn serde_json_lite(entries: &[(&str, &str)]) -> String {
    let items: Vec<String> = entries
        .iter()
        .map(|(name, features)| format!(r#"{{"name":"{name}","features":"{features}"}}"#))
        .collect();
    format!("[{}]", items.join(","))
}
