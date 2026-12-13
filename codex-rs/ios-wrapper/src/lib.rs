//! Helix Shell (iOS): `codex exec` as an in-process ios_system command.
// Same limit as exec/src/main.rs: the async state machines exceed the default query depth.
#![recursion_limit = "256"]
use clap::Parser;
use std::ffi::CStr;
use std::ffi::c_char;
use std::ffi::c_int;
use std::panic::AssertUnwindSafe;
use std::panic::catch_unwind;

fn run(args: Vec<String>) -> anyhow::Result<()> {
    anyhow::ensure!(
        args.get(1).is_some_and(|arg| arg == "exec"),
        "only `codex exec` runs in Helix Shell"
    );
    let mut cli = codex_exec::Cli::try_parse_from(&args[1..])?;
    // The session's environment and directory belong to this thread; Codex's own threads see
    // the process's. Read both here and hand them over.
    codex_utils_home_dir::pin_codex_home()?;
    let cwd = std::env::current_dir()?;
    cli.cwd = Some(match cli.cwd.take() {
        Some(dir) => cwd.join(dir),
        None => cwd,
    });
    codex_arg0::arg0_dispatch_or_else(|arg0_paths| codex_exec::run_main(cli, arg0_paths))
}

/// # Safety
/// `argv` must hold `argc` valid NUL-terminated strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn codex_exec_main(argc: c_int, argv: *const *const c_char) -> c_int {
    let args = (0..argc.max(0) as usize)
        .map(|i| unsafe { CStr::from_ptr(*argv.add(i)) }.to_string_lossy().into_owned())
        .collect();
    match catch_unwind(AssertUnwindSafe(|| run(args))) {
        Ok(Ok(())) => 0,
        Ok(Err(err)) => {
            eprintln!("codex: {err:#}");
            1
        }
        // A panic, or an upstream `exit`, which ios_system turns into the end of that thread.
        Err(_) => 101,
    }
}
