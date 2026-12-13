//! iOS (Helix Shell): `codex exec` runs on a command thread inside the host app, whose fds 0 to 2
//! are the first session's terminal and the app's log. The in-process entry reads the command's
//! own streams on that thread and hands them over here before the run starts.
use std::fs::File;
use std::io::Read;
use std::io::Write;
use std::os::fd::AsFd;
use std::os::fd::OwnedFd;
use std::sync::Arc;
use std::sync::RwLock;

pub struct CommandStreams {
    pub stdin: File,
    /// Whether the terminal feeds stdin, which then holds no prompt (Helix has no tty).
    pub stdin_is_terminal: bool,
    pub stdout: File,
    pub stderr: File,
}

/// The status of a run that reached one of exec's `exit` calls. Under ios_system `exit` would
/// end only the calling thread, so the run unwinds to the entry with this payload instead.
pub struct ExitStatus(pub i32);

// shortcut: one command's streams for the whole process, like the pinned Codex home, so two runs
// at once print through the later one's; keep them per run when sessions run Codex together.
static STREAMS: RwLock<Option<Arc<CommandStreams>>> = RwLock::new(None);

/// Sets the streams every later print and prompt read uses; `None` closes them.
pub fn set_streams(streams: Option<CommandStreams>) {
    if let Ok(mut current) = STREAMS.write() {
        *current = streams.map(Arc::new);
    }
}

fn current() -> Option<Arc<CommandStreams>> {
    STREAMS.read().ok()?.clone()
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
