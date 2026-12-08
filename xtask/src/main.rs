//! Developer entry points for checks that operate on the entire workspace.
#![forbid(unsafe_code)]

mod c_test;

use std::{
    env,
    path::Path,
    process::{Command, ExitCode},
};

fn run(cargo: &std::ffi::OsStr, args: &[&str]) -> Result<(), String> {
    let status = Command::new(cargo)
        .args(args)
        .status()
        .map_err(|e| e.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("cargo {} exited with {status}", args.join(" ")))
    }
}

fn task() -> Result<(), String> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("workspace root");
    env::set_current_dir(root).map_err(|e| e.to_string())?;
    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut arguments = env::args().skip(1);
    let task = arguments.next();
    if arguments.next().is_some() {
        return Err("expected one task name".into());
    }
    match task.as_deref() {
        Some("check") => {
            run(&cargo, &["fmt", "--all", "--", "--check"])?;
            run(
                &cargo,
                &[
                    "clippy",
                    "--locked",
                    "--workspace",
                    "--all-targets",
                    "--all-features",
                    "--",
                    "-D",
                    "warnings",
                ],
            )?;
            run(&cargo, &["doc", "--locked", "--workspace", "--no-deps"])?;
            Ok(())
        }
        Some("test") => {
            run(&cargo, &["build", "--locked", "--workspace", "--examples"])?;
            run(&cargo, &["build", "--locked", "--workspace"])?;
            run(
                &cargo,
                &[
                    "test",
                    "--locked",
                    "--workspace",
                    "--tests",
                    "--",
                    "--nocapture",
                ],
            )?;
            c_test::run()
        }
        Some("windows-check") => run(
            &cargo,
            &[
                "check",
                "--locked",
                "--workspace",
                "--all-targets",
                "--target",
                "x86_64-pc-windows-msvc",
            ],
        ),
        _ => Err("usage: cargo xtask <check|test|windows-check>".into()),
    }
}

fn main() -> ExitCode {
    if let Err(error) = task() {
        eprintln!("{error}");
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}
