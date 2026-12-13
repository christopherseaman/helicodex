//! Helix Shell (iOS): `codex exec` as an in-process ios_system command.
// Same limit as exec/src/main.rs: the async state machines exceed the default query depth.
#![recursion_limit = "256"]
use clap::Parser;
use codex_exec::ios::CommandStreams;
use codex_exec::ios::ExitStatus;
use std::cell::RefCell;
use std::ffi::CStr;
use std::ffi::c_char;
use std::ffi::c_int;
use std::fs::File;
use std::os::fd::FromRawFd;
use std::panic::AssertUnwindSafe;
use std::panic::catch_unwind;
use std::sync::Arc;

unsafe extern "C" {
    // ios_system's getters for the calling command thread's streams.
    fn ios_stdin() -> *mut libc::FILE;
    fn ios_stdout() -> *mut libc::FILE;
    fn ios_stderr() -> *mut libc::FILE;
}

thread_local! {
    // Dropped when the command's thread ends; ios_system's cancel (Ctrl-C) then interrupts the turn.
    static COMMAND: RefCell<Option<tokio::sync::watch::Sender<()>>> = const { RefCell::new(None) };
}

/// A duplicate of the descriptor behind one of this thread's streams; /dev/null for none.
fn dup_stream(stream: *mut libc::FILE) -> std::io::Result<File> {
    if stream.is_null() {
        return File::options().read(true).write(true).open("/dev/null");
    }
    let fd = unsafe { libc::dup(libc::fileno(stream)) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}

/// The command's streams, read on its thread: Codex's own threads see only the process's fds.
fn command_streams() -> std::io::Result<CommandStreams> {
    let stdin = unsafe { ios_stdin() };
    // brush marks the stdin that the terminal feeds; Helix has no tty, so this stands in for isatty(0).
    let interactive = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"brush_stdin_is_interactive".as_ptr()) };
    let stdin_is_terminal = !stdin.is_null()
        && !interactive.is_null()
        && unsafe { std::mem::transmute::<*mut libc::c_void, extern "C" fn(*mut libc::FILE) -> bool>(interactive)(stdin) };
    let (command, alive) = tokio::sync::watch::channel(());
    COMMAND.set(Some(command));
    Ok(CommandStreams {
        stdin: dup_stream(stdin)?,
        stdin_is_terminal,
        stdout: dup_stream(unsafe { ios_stdout() })?,
        stderr: dup_stream(unsafe { ios_stderr() })?,
        command: alive,
    })
}

/// `codex login --device-auth`, whose upstream prompt prints with `println!` to the process's fd 1.
async fn device_login() -> anyhow::Result<()> {
    let config = codex_core::config::Config::load_with_cli_overrides(Vec::new()).await?;
    let opts = codex_login::ServerOptions::new(
        config.codex_home.to_path_buf(),
        codex_login::CLIENT_ID.to_string(),
        config.auth_config().effective_chatgpt_workspaces(),
        config.cli_auth_credentials_store_mode,
        config.auth_keyring_backend_kind(),
        config.auth_route_config(),
    );
    let code = codex_login::request_device_code(&opts).await?;
    codex_exec::ios::print(false, format_args!("Open {} and enter the code {}.", code.verification_url, code.user_code));
    tokio::select! {
        done = codex_login::complete_device_code_login(opts, code) => done?,
        Ok(()) = codex_exec::ios::ctrl_c() => anyhow::bail!("interrupted"),
    }
    codex_exec::ios::print(false, format_args!("Successfully logged in"));
    Ok(())
}

/// arg0's runtime, without its PATH aliases and `.env` load: every thread of it first calls `enter`.
fn block_on<Fut: Future<Output = anyhow::Result<()>>>(
    enter: impl Fn() + Send + Sync + 'static,
    main: impl FnOnce() -> Fut + Send + 'static,
) -> anyhow::Result<()> {
    let stack = 16 << 20; // arg0's THREAD_STACK_SIZE_BYTES
    let thread = std::thread::Builder::new().name("codex-main".into()).stack_size(stack).spawn(move || {
        enter();
        let mut builder = tokio::runtime::Builder::new_multi_thread();
        builder.enable_all().thread_stack_size(stack).on_thread_start(enter);
        builder.build()?.block_on(main())
    })?;
    thread.join().unwrap_or_else(|payload| std::panic::resume_unwind(payload))
}

fn run(args: Vec<String>, streams: Arc<CommandStreams>) -> anyhow::Result<()> {
    // The session's environment and Codex home belong to this thread; Codex's own threads see
    // the app's. Read them here and hand them, with the streams, to every thread of the run.
    let home = codex_utils_home_dir::find_codex_home()?;
    let vars: Vec<(String, String)> = std::env::vars().collect();
    let enter = move || {
        codex_exec::ios::set_streams(Arc::clone(&streams));
        codex_protocol::shell_environment::pin_env(vars.clone());
        codex_utils_home_dir::pin_codex_home(home.clone());
    };
    if args.get(1..).is_some_and(|rest| rest == ["login", "--device-auth"]) {
        return block_on(enter, device_login);
    }
    anyhow::ensure!(
        args.get(1).is_some_and(|arg| arg == "exec"),
        "only `codex exec` and `codex login --device-auth` run in Helix Shell"
    );
    let mut cli = codex_exec::Cli::try_parse_from(&args[1..])?;
    let cwd = std::env::current_dir()?;
    cli.cwd = Some(match cli.cwd.take() {
        Some(dir) => cwd.join(dir),
        None => cwd,
    });
    let paths = codex_arg0::Arg0DispatchPaths { codex_self_exe: std::env::current_exe().ok(), ..Default::default() };
    block_on(enter, move || codex_exec::run_main(cli, paths))
}

/// # Safety
/// `argv` must hold `argc` valid NUL-terminated strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn codex_exec_main(argc: c_int, argv: *const *const c_char) -> c_int {
    let args = (0..argc.max(0) as usize)
        .map(|i| unsafe { CStr::from_ptr(*argv.add(i)) }.to_string_lossy().into_owned())
        .collect();
    let streams = match command_streams() {
        Ok(streams) => Arc::new(streams),
        Err(err) => {
            eprintln!("codex: no command streams: {err}");
            return 1;
        }
    };
    codex_exec::ios::set_streams(Arc::clone(&streams));
    match catch_unwind(AssertUnwindSafe(|| run(args, streams))) {
        Ok(Ok(())) => 0,
        Ok(Err(err)) => match err.downcast_ref::<clap::Error>() {
            // Help and usage errors, with clap's own streams and statuses (0 and 2).
            Some(err) => {
                let text = err.render().to_string();
                codex_exec::ios::print(err.use_stderr(), format_args!("{}", text.trim_end()));
                err.exit_code()
            }
            None => {
                codex_exec::ios::print(true, format_args!("codex: {err:#}"));
                1
            }
        },
        // One of exec's `exit` calls, or a panic.
        Err(payload) => payload.downcast_ref::<ExitStatus>().map_or(101, |status| status.0),
    }
}
