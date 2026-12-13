//! iOS (Helix Shell): `codex exec` runs on a command thread inside the host app, whose fds 0 to 2
//! are the first session's terminal and the app's log. The in-process entry reads the command's
//! own streams on that thread and hands them to every thread of the run.
use std::cell::RefCell;
use std::fs::File;
use std::io::Read;
use std::io::Write;
use std::os::fd::AsFd;
use std::os::fd::OwnedFd;
use std::sync::Arc;

pub struct CommandStreams {
    pub stdin: File,
    /// Whether the terminal feeds stdin, which then holds no prompt (Helix has no tty).
    pub stdin_is_terminal: bool,
    pub stdout: File,
    pub stderr: File,
    /// Closes when the command's thread ends, which ios_system's cancel (Ctrl-C) brings early.
    pub command: tokio::sync::watch::Receiver<()>,
}

/// The status of a run that reached one of exec's `exit` calls. Under ios_system `exit` would
/// end only the calling thread, so the run unwinds to the entry with this payload instead.
pub struct ExitStatus(pub i32);

thread_local! {
    static STREAMS: RefCell<Option<Arc<CommandStreams>>> = const { RefCell::new(None) };
}

/// Sets the streams every later print and prompt read on the calling thread uses.
pub fn set_streams(streams: Arc<CommandStreams>) {
    STREAMS.set(Some(streams));
}

fn current() -> Option<Arc<CommandStreams>> {
    STREAMS.with_borrow(Clone::clone)
}

/// exec's Ctrl-C: the command's thread has ended.
pub(crate) async fn ctrl_c() -> std::io::Result<()> {
    let mut command = current().ok_or(std::io::ErrorKind::NotFound)?.command.clone();
    let _ = command.changed().await;
    Ok(())
}

/// `println!` and `eprintln!` in this crate.
pub fn print(error: bool, args: std::fmt::Arguments<'_>) {
    match current() {
        Some(streams) => {
            let _ = writeln!(if error { &streams.stderr } else { &streams.stdout }, "{args}");
        }
        None if error => std::eprintln!("{args}"),
        None => std::println!("{args}"),
    }
}

/// The writer for exec's log lines.
pub(crate) fn stderr() -> Box<dyn Write> {
    match current().and_then(|streams| streams.stderr.try_clone().ok()) {
        Some(stderr) => Box::new(stderr),
        None => Box::new(std::io::stderr()),
    }
}

/// Descriptors for exec's output thread.
pub(crate) fn output_fds() -> std::io::Result<(OwnedFd, OwnedFd)> {
    match current() {
        Some(streams) => Ok((streams.stdout.try_clone()?.into(), streams.stderr.try_clone()?.into())),
        None => Ok((
            std::io::stdout().as_fd().try_clone_to_owned()?,
            std::io::stderr().as_fd().try_clone_to_owned()?,
        )),
    }
}

pub(crate) fn stdin_is_terminal() -> bool {
    current().is_none_or(|streams| streams.stdin_is_terminal)
}

pub(crate) fn read_stdin(bytes: &mut Vec<u8>) -> std::io::Result<usize> {
    match current() {
        Some(streams) => (&streams.stdin).read_to_end(bytes),
        None => Ok(0),
    }
}
