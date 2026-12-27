//! Keep the native host out of Rune's hot-build mirror.
use std::{
    env, io,
    process::{Command, ExitCode},
};

fn main() -> io::Result<ExitCode> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()?;
    let mut args = env::args_os().skip(1);
    let mut command = match args.next().as_deref().and_then(|s| s.to_str()) {
        Some("--mv2") => {
            let python = env::var_os("BROWSER_PYTHON")
                .unwrap_or_else(|| if cfg!(windows) { "python" } else { "python3" }.into());
            let mut cmd = Command::new(python);
            cmd.args(["-B", "scripts/build_cef.py"]).args(args);
            cmd
        }
        Some("--ublock") => {
            let mut cmd = Command::new(env!("CARGO"));
            if env::args_os().nth(2).as_deref() == Some(std::ffi::OsStr::new("--test")) {
                cmd.args([
                    "test",
                    "--locked",
                    "-p",
                    "browser",
                    "ublock_origin_live",
                    "--",
                    "--ignored",
                    "--nocapture",
                ]);
            } else {
                cmd.args(["run", "--locked", "-p", "browser", "--"])
                    .args(args);
            }
            cmd
        }
        _ => {
            let mut cmd = Command::new("rune");
            // Rune mirrors only the UI workspace. The native build and pinned
            // extension inputs must continue to resolve in this checkout.
            cmd.env("BROWSER_WORKSPACE_ROOT", &root)
                .args(["dev", "--manifest-path", "crates/browser/Cargo.toml"])
                .args(env::args_os().skip(1));
            cmd
        }
    };
    let status = command.current_dir(root).status()?;
    Ok(if status.success() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}
