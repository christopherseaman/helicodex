//! Helix Shell (iOS): an app has no child processes, so the host app runs each command in-process.
use std::ffi::CString;
use std::ffi::c_char;
use std::ffi::c_int;
use std::ffi::c_void;
use std::io::Read;
use std::os::fd::IntoRawFd;
use std::os::unix::ffi::OsStrExt;
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;

use anyhow::Result;
use codex_utils_pty::ProcessDriver;
use codex_utils_pty::SpawnedProcess;
use tokio::sync::broadcast;
use tokio::sync::mpsc;
use tokio::sync::oneshot;

use crate::SpawnRequest;

/// `helix_codex_run` in the host app: runs `argv` in `cwd` with `envp` on the calling thread, on
/// the descriptors `fds` (stdin, stdout, stderr), which it closes, and returns the exit status.
/// `session` starts at 0 and names the command for `helix_codex_kill`.
type Run = unsafe extern "C" fn(
    argv: *const *const c_char,
    cwd: *const c_char,
    envp: *const *const c_char,
    fds: *const c_int,
    session: *const AtomicUsize,
) -> c_int;
type Kill = unsafe extern "C" fn(session: *const AtomicUsize);

fn host_symbol(name: &std::ffi::CStr) -> Result<*mut c_void> {
    // SAFETY: a NUL-terminated name; the host app exports the symbol or the lookup is null.
    let symbol = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
    anyhow::ensure!(!symbol.is_null(), "the host app does not export {name:?}");
    Ok(symbol)
}

fn pointers(strings: &[CString]) -> Vec<*const c_char> {
    let terminator = std::iter::once(std::ptr::null());
    strings.iter().map(|s| s.as_ptr()).chain(terminator).collect()
}

/// A pipe whose read end is forwarded in chunks until the host closes the write end.
// shortcut: a receiver 256 chunks behind loses output (broadcast has no back-pressure, as in the
// Windows backend); bound the reader when a command's full output must survive.
fn output_pipe() -> Result<(broadcast::Receiver<Vec<u8>>, std::io::PipeWriter)> {
    let (mut reader, writer) = std::io::pipe()?;
    let (tx, rx) = broadcast::channel(256);
    std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(count) => drop(tx.send(buf[..count].to_vec())),
                // A signal handler that ran on this thread; the command's output goes on.
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
    });
    Ok((rx, writer))
}

pub(crate) fn spawn_process(request: &SpawnRequest<'_>) -> Result<SpawnedProcess> {
    anyhow::ensure!(
        !request.tty && !request.stdin_open,
        "iOS runs a command without a terminal or stdin: use tty=false"
    );
    // SAFETY: the host app defines both symbols with these signatures.
    let run: Run = unsafe { std::mem::transmute(host_symbol(c"helix_codex_run")?) };
    let kill: Kill = unsafe { std::mem::transmute(host_symbol(c"helix_codex_kill")?) };
    let argv = std::iter::once(request.program.as_bytes())
        .chain(request.args.iter().map(String::as_bytes))
        .map(CString::new)
        .collect::<Result<Vec<_>, _>>()?;
    let cwd = CString::new(request.cwd.as_os_str().as_bytes())?;
    let envp = request
        .env
        .iter()
        .map(|(name, value)| CString::new(format!("{name}={value}")))
        .collect::<Result<Vec<_>, _>>()?;
    let stdin = std::fs::File::open("/dev/null")?;
    let (stdout_rx, stdout) = output_pipe()?;
    let (stderr_rx, stderr) = output_pipe()?;
    let session = Arc::new(AtomicUsize::new(0));
    let (exit_tx, exit_rx) = oneshot::channel();
    let command_session = Arc::clone(&session);
    std::thread::Builder::new()
        .name("codex-command".to_string())
        .spawn(move || {
            let fds = [stdin.into_raw_fd(), stdout.into_raw_fd(), stderr.into_raw_fd()];
            // SAFETY: NULL-terminated vectors of NUL-terminated strings and three owned
            // descriptors, all alive for the call; the host closes the descriptors.
            let status = unsafe {
                run(
                    pointers(&argv).as_ptr(),
                    cwd.as_ptr(),
                    pointers(&envp).as_ptr(),
                    fds.as_ptr(),
                    Arc::as_ptr(&command_session),
                )
            };
            let _ = exit_tx.send(status);
        })?;
    Ok(codex_utils_pty::spawn_from_driver(ProcessDriver {
        // No stdin: the receiver is gone, so a write reports a closed stdin.
        writer_tx: mpsc::channel(1).0,
        stdout_rx,
        stderr_rx: Some(stderr_rx),
        exit_rx,
        // SAFETY: the closure keeps the session alive; the host accepts an ended session.
        terminator: Some(Box::new(move || unsafe { kill(Arc::as_ptr(&session)) })),
        writer_handle: None,
        resizer: None,
    }))
}
