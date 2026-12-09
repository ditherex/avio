//! Compiles a C program against include/media.h and the built library, then runs it.
use std::{
    path::{Path, PathBuf},
    process::Command,
};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The directory holding the media shared library built for this test run.
fn library_dir() -> PathBuf {
    let name = if cfg!(windows) {
        "media.dll".to_owned()
    } else {
        format!("libmedia{}", std::env::consts::DLL_SUFFIX)
    };
    // Integration tests do not link the cdylib, so build (or reuse) it explicitly.
    run(Command::new(env!("CARGO")).args(["build", "--locked", "-q", "-p", "media-capi"]));
    let exe = std::env::current_exe().expect("test executable path");
    let mut candidates: Vec<PathBuf> = std::env::var_os("CARGO_TARGET_DIR")
        .map(|target| PathBuf::from(target).join("debug"))
        .into_iter()
        .collect();
    candidates.extend(exe.ancestors().skip(1).map(Path::to_path_buf));
    candidates.push(root().join("target/debug"));
    candidates
        .into_iter()
        .find(|directory| directory.join(&name).is_file())
        .unwrap_or_else(|| {
            panic!(
                "{name} not found near {}; run cargo build -p media-capi",
                exe.display()
            )
        })
}

fn run(command: &mut Command) {
    eprintln!("Running {command:?}");
    let output = command.output().expect("start command");
    eprintln!("{}", String::from_utf8_lossy(&output.stdout));
    eprintln!("{}", String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "{command:?} exited with {}",
        output.status
    );
}

#[cfg(unix)]
fn compile(source: &Path, library: &Path, executable: &Path) {
    let mut compiler = Command::new("clang");
    compiler.args(["-std=c11", "-Wall", "-Wextra", "-Wshadow", "-Werror"]);
    if cfg!(target_os = "linux") {
        compiler.arg("-fuse-ld=lld");
    }
    run(compiler
        .arg("-I")
        .arg(root().join("include"))
        .arg(source)
        .arg(library.join(format!("libmedia{}", std::env::consts::DLL_SUFFIX)))
        .args(["-Xlinker", "-rpath", "-Xlinker"])
        .arg(library)
        .arg("-o")
        .arg(executable));
}

#[cfg(windows)]
fn compile(source: &Path, library: &Path, executable: &Path) {
    use std::ffi::OsString;
    let mut object = OsString::from("/Fo");
    object.push(library.join("media-player-api.obj"));
    let mut program = OsString::from("/Fe");
    program.push(executable);
    run(Command::new("cl")
        .args(["/nologo", "/std:c11", "/W4", "/WX", "/I"])
        .arg(root().join("include"))
        .arg(source)
        .arg(object)
        .arg(program)
        .arg("/link")
        .arg(library.join("media.dll.lib")));
}

#[test]
fn c_program_uses_events_properties_and_media_info() {
    let library = library_dir();
    let executable = library.join(format!("media-player-api{}", std::env::consts::EXE_SUFFIX));
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/player_api.c");
    compile(&source, &library, &executable);
    let fixtures = root().join("tests/fixtures");
    run(Command::new(&executable)
        .arg(fixtures.join("pcm.wav"))
        .arg(fixtures.join("planar.y4m"))
        .arg(fixtures.join("missing.wav")));
}
