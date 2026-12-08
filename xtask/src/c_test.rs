//! Build and execute the C example against the just-built shared library.

use std::path::Path;
use std::process::Command;

pub(crate) fn run() -> Result<(), String> {
    let root = std::env::current_dir().map_err(|error| format!("Find repository root: {error}"))?;
    let target = std::env::var_os("CARGO_TARGET_DIR").unwrap_or_else(|| "target".into());
    let debug = root.join(target).join("debug");
    let executable = debug.join(format!("media-play{}", std::env::consts::EXE_SUFFIX));

    build(&root, &debug, &executable)?;
    play(&executable, "headless", "audio", "tests/fixtures/pcm.wav")?;
    play(
        &executable,
        "headless",
        "video",
        "tests/fixtures/planar.y4m",
    )?;

    #[cfg(windows)]
    {
        let mp4 = "tests/fixtures/sample.mp4";
        play(&executable, "window", "video", mp4)?;
        match windows_output::default_audio_endpoint_available() {
            Ok(true) => match play(&executable, "platform", "video", mp4) {
                Ok(()) => println!("C_WASAPI=passed"),
                Err(error) => {
                    eprintln!("C_WASAPI=failed");
                    return Err(error);
                }
            },
            Ok(false) => println!("C_WASAPI=skipped_no_default_audio_endpoint"),
            Err(error) => {
                eprintln!("C_WASAPI=failed_endpoint_probe");
                return Err(format!("Probe the default audio render endpoint: {error}"));
            }
        }
    }
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn build(root: &Path, debug: &Path, executable: &Path) -> Result<(), String> {
    let mut compiler = Command::new("clang");
    compiler.args(["-std=c11", "-Wall", "-Wextra", "-Werror"]);
    if cfg!(target_os = "linux") {
        compiler.arg("-fuse-ld=lld");
    }
    run_command(
        compiler
            .arg("-I")
            .arg(root.join("include"))
            .arg(root.join("examples/play.c"))
            .arg(debug.join(format!("libmedia{}", std::env::consts::DLL_SUFFIX)))
            .args(["-Xlinker", "-rpath", "-Xlinker"])
            .arg(debug)
            .arg("-o")
            .arg(executable),
    )
}

#[cfg(windows)]
fn build(root: &Path, debug: &Path, executable: &Path) -> Result<(), String> {
    use std::ffi::OsString;

    let mut object = OsString::from("/Fo");
    object.push(debug.join("media-play.obj"));
    let mut program = OsString::from("/Fe");
    program.push(executable);
    run_command(
        Command::new("cl")
            .args(["/nologo", "/std:c11", "/W4", "/WX", "/I"])
            .arg(root.join("include"))
            .arg(root.join("examples/play.c"))
            .arg(object)
            .arg(program)
            .arg("/link")
            .arg(debug.join("media.dll.lib")),
    )
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn build(_root: &Path, _debug: &Path, _executable: &Path) -> Result<(), String> {
    Err("The C integration runner requires a Linux, macOS, or Windows host".into())
}

fn play(executable: &Path, mode: &str, stream: &str, fixture: &str) -> Result<(), String> {
    run_command(Command::new(executable).args([mode, stream, fixture]))
}

fn run_command(command: &mut Command) -> Result<(), String> {
    eprintln!("Running {command:?}");
    let status = command
        .status()
        .map_err(|error| format!("Could not start {command:?}: {error}"))?;
    if !status.success() {
        return Err(format!("{command:?} exited with {status}"));
    }
    Ok(())
}
