mod interrupt;
#[cfg(all(unix, test))]
use interrupt::run_in_signal_subprocess;
pub use interrupt::{
    InterruptPolicy, check_interrupted, install_handler, interrupted, interruption,
    report_interrupted,
};
use interrupt::{InterruptRegistration, during_handoff, interrupt_error, report_during_handoff};

use std::io::{self, Read};
use std::process::{ChildStderr, ChildStdout, Command, ExitStatus, Output, Stdio};
use std::sync::{Arc, mpsc};
use std::thread;

use crate::failure::join_results;
#[cfg(unix)]
use crate::failure::with_cleanup;
use crate::logger::write_diagnostic;

fn child_result<T>(
    work: Result<T, impl Into<anyhow::Error>>,
    status: io::Result<ExitStatus>,
) -> anyhow::Result<(T, ExitStatus)> {
    join_results(work, status, "Could not wait for child process")
}

fn forward_diagnostics(mut errors: ChildStderr) {
    if during_handoff(|| io::copy(&mut errors, &mut io::stderr()).map(|_| ())).is_err()
        && let Err(error) = io::copy(&mut errors, &mut io::sink())
    {
        report_during_handoff(format_args!("Cannot drain Git diagnostics: {error}"));
    }
}

pub fn run_diagnostic(command: &mut Command) -> anyhow::Result<ExitStatus> {
    crate::check_interrupted()?;
    command.stdin(Stdio::null()).stdout(Stdio::null());
    #[cfg(unix)]
    {
        command.stderr(Stdio::piped());
        let (status, ()) = with_group(command, ChildMode::Foreground, |child, _| {
            forward_diagnostics(child.stderr.take().expect("piped diagnostics"));
            Ok(())
        })?;
        Ok(status)
    }
    #[cfg(windows)]
    status(command.stderr(Stdio::inherit()))
}

pub fn exchange(
    policy: InterruptPolicy,
    command: &mut Command,
    communicate: impl FnOnce(
        std::process::ChildStdin,
        std::process::ChildStdout,
        &TransactionChild<'_>,
    ) -> anyhow::Result<()>,
) -> anyhow::Result<ExitStatus> {
    policy.check()?;
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let interact = |child: &mut std::process::Child, foreground: &Foreground| {
        thread::scope(|scope| {
            let input = child.stdin.take().expect("piped input");
            let errors = child.stderr.take().expect("piped diagnostics");
            thread::Builder::new().spawn_scoped(scope, move || {
                forward_diagnostics(errors);
            })?;
            let output = child.stdout.take().expect("piped output");
            #[cfg(windows)]
            let _ = foreground;
            let transaction_child = TransactionChild {
                #[cfg(unix)]
                foreground,
                #[cfg(windows)]
                child: std::cell::RefCell::new(child),
            };
            communicate(input, output, &transaction_child)
        })
    };
    #[cfg(unix)]
    {
        with_group(command, ChildMode::Transaction(policy), interact).map(|(status, ())| status)
    }
    #[cfg(windows)]
    {
        let mut child = command.spawn()?;
        let result = interact(&mut child, &Foreground {});
        let ((), status) = child_result(result, child.wait())?;
        Ok(status)
    }
}

pub fn confirmation_line() -> io::Result<String> {
    let (writer, reader) = mpsc::channel();
    let cancel_writer = writer.clone();
    let _registration = InterruptRegistration::new(move || {
        if cancel_writer.send(Err(interrupt_error())).is_err() {
            write_diagnostic(format_args!("Could not cancel the confirmation prompt."));
        }
    });
    thread::Builder::new().spawn(move || {
        let mut answer = String::new();
        let result = io::stdin().read_line(&mut answer).map(|_| answer);
        if let Err(mpsc::SendError(Err(error))) = writer.send(result) {
            write_diagnostic(format_args!("Could not read the confirmation: {error}"));
        }
    })?;
    reader.recv().map_err(io::Error::other)?
}

pub fn output(command: &mut Command) -> anyhow::Result<Output> {
    run(command.stdout(Stdio::piped()).stderr(Stdio::piped()))
}

pub fn probe(command: &mut Command) -> anyhow::Result<Output> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    return run_group(command, ChildMode::Probe);
    #[cfg(windows)]
    run(command)
}

pub fn protected_output(command: &mut Command) -> anyhow::Result<Output> {
    #[cfg(unix)]
    return run_group(
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
        ChildMode::Protected,
    );
    #[cfg(windows)]
    Ok(command.output()?)
}

pub fn status(command: &mut Command) -> anyhow::Result<ExitStatus> {
    Ok(run(command)?.status)
}

fn read_all(mut stream: impl Read) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    stream.read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn read_streams(
    stdout: Option<ChildStdout>,
    stderr: Option<ChildStderr>,
) -> io::Result<(Vec<u8>, Vec<u8>)> {
    match (stdout, stderr) {
        (Some(stdout), Some(stderr)) => thread::scope(|scope| {
            let stderr = thread::Builder::new().spawn_scoped(scope, || read_all(stderr))?;
            let stdout = read_all(stdout)?;
            Ok((
                stdout,
                stderr.join().expect("reading a stream does not panic")?,
            ))
        }),
        (Some(stdout), None) => Ok((read_all(stdout)?, Vec::new())),
        (None, Some(stderr)) => Ok((Vec::new(), read_all(stderr)?)),
        (None, None) => Ok((Vec::new(), Vec::new())),
    }
}

#[cfg(unix)]
enum ChildMode {
    Foreground,
    Probe,
    Protected,
    Transaction(InterruptPolicy),
}

#[cfg(unix)]
impl ChildMode {
    fn noninteractive(&self) -> Option<&'static str> {
        match self {
            Self::Probe => Some("probe"),
            Self::Protected => Some("command"),
            Self::Foreground | Self::Transaction(_) => None,
        }
    }
}

#[cfg(unix)]
fn run(command: &mut Command) -> anyhow::Result<Output> {
    run_group(command, ChildMode::Foreground)
}

#[cfg(unix)]
fn run_group(command: &mut Command, mode: ChildMode) -> anyhow::Result<Output> {
    let (status, (stdout, stderr)) = with_group(command, mode, |child, _| {
        Ok(read_streams(child.stdout.take(), child.stderr.take())?)
    })?;
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

struct Foreground {
    #[cfg(unix)]
    tty: Option<std::fs::File>,
    #[cfg(unix)]
    group: Arc<interrupt::ProcessGroup>,
}

pub struct TransactionChild<'a> {
    #[cfg(unix)]
    foreground: &'a Foreground,
    #[cfg(windows)]
    child: std::cell::RefCell<&'a mut std::process::Child>,
}

impl TransactionChild<'_> {
    pub fn verify(&self) -> anyhow::Result<()> {
        #[cfg(unix)]
        let exited = self.foreground.group.exited()?;
        #[cfg(windows)]
        let exited = self.child.borrow_mut().try_wait()?.is_some();
        anyhow::ensure!(!exited, "Git exited before the transaction finished");
        Ok(())
    }

    // Let Git's hooks read the terminal, but route Ctrl-C to us while we hold its reservation.
    pub fn while_prepared<T>(
        &self,
        action: impl FnOnce() -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        #[cfg(unix)]
        self.foreground.restore()?;
        let result = self.verify().and_then(|()| action());
        #[cfg(unix)]
        let result = with_cleanup(result, self.foreground.handoff(), "Terminal handoff failed");
        result
    }
}

#[cfg(unix)]
impl Foreground {
    fn wait(&self, mode: ChildMode, finished: mpsc::Receiver<()>) -> io::Result<()> {
        use nix::sys::signal::{Signal, raise};
        use nix::unistd::{getpgrp, tcgetpgrp};
        use rustix::process::{WaitId, WaitIdOptions, waitid};

        // Keep the leader unreaped until its cancellation handler is gone. Otherwise
        // a new process group could reuse the ID while we still target it.
        let options = WaitIdOptions::EXITED | WaitIdOptions::NOWAIT | WaitIdOptions::STOPPED;
        let wait = |flags| rustix::io::retry_on_intr(|| waitid(WaitId::Pid(self.group.pid), flags));
        while let Some(event) = wait(options)? {
            if event.exited() || event.killed() || event.dumped() {
                if self.group.cancelled()
                    || (self.tty.is_some()
                        && event.terminating_signal() == Some(Signal::SIGINT as i32))
                {
                    // A descendant can outlive the leader with or without a copy of the pipes.
                    let _pipe_wait = finished.recv_timeout(std::time::Duration::from_secs(2));
                    self.group.signal(Signal::SIGKILL);
                }
                return Ok(());
            }
            if event.continued() {
                wait(WaitIdOptions::CONTINUED | WaitIdOptions::NOHANG)?;
                continue;
            }
            if !event.stopped() {
                return Err(io::Error::other("Unexpected child wait status"));
            }
            if wait(WaitIdOptions::STOPPED | WaitIdOptions::NOHANG)?.is_none() {
                continue;
            }
            if let Some(kind) = mode.noninteractive() {
                return Err(io::Error::other(format!(
                    "A noninteractive {kind} was stopped; it cannot read the terminal",
                )));
            }
            if self.group.cancelled() {
                self.group.signal(Signal::SIGCONT);
                continue;
            }
            let Some(tty) = &self.tty else {
                return Err(io::Error::other(
                    "A child stopped without control of the terminal. Run worktree-add in the foreground.",
                ));
            };
            self.restore()?;
            // The shell knows about our job, not the group we lent the terminal to.
            // A background resume must not take the terminal away from the shell.
            loop {
                raise(Signal::SIGTSTP)?;
                if tcgetpgrp(tty)? == getpgrp() {
                    break;
                }
            }
            self.handoff()?;
        }
        Err(io::Error::other("Missing child status"))
    }

    fn handoff(&self) -> io::Result<()> {
        use nix::sys::signal::{Signal, killpg};
        if let Some(tty) = &self.tty {
            // Resume a child that tried to read before the handoff. On macOS,
            // SIGCONT can fail with EPERM when the child already exited.
            let group = self.group.pgid();
            let handoff =
                nix::unistd::tcsetpgrp(tty, group).and_then(|()| killpg(group, Signal::SIGCONT));
            if let Err(error) = handoff
                && !self.group.exited()?
            {
                return Err(error.into());
            }
        }
        Ok(())
    }

    fn restore(&self) -> io::Result<()> {
        use nix::unistd::{getpgrp, tcsetpgrp};
        if let Some(tty) = &self.tty {
            during_handoff(|| tcsetpgrp(tty, getpgrp()).map_err(io::Error::from))?;
        }
        Ok(())
    }
}

#[cfg(unix)]
fn with_group<T>(
    command: &mut Command,
    mode: ChildMode,
    interact: impl FnOnce(&mut std::process::Child, &Foreground) -> anyhow::Result<T>,
) -> anyhow::Result<(ExitStatus, T)> {
    use nix::sys::signal::Signal;
    use nix::unistd::{getpgrp, tcgetpgrp};
    use std::os::unix::process::ExitStatusExt;

    let policy = match mode {
        ChildMode::Foreground | ChildMode::Probe => InterruptPolicy::Cancellable,
        ChildMode::Protected => InterruptPolicy::FinishCleanup,
        ChildMode::Transaction(policy) => policy,
    };
    policy.check()?;
    let first_signal = match mode {
        ChildMode::Protected => Signal::SIGKILL,
        ChildMode::Foreground | ChildMode::Probe | ChildMode::Transaction(_) => Signal::SIGTERM,
    };
    let parent = getpgrp();
    // Hooks may read /dev/tty even if the caller redirected standard input.
    let terminal = if mode.noninteractive().is_some() {
        None
    } else {
        std::fs::File::open("/dev/tty")
            .ok()
            .filter(|tty| tcgetpgrp(tty).ok() == Some(parent))
    };
    let interrupt::SpawnedGroup {
        mut child,
        group,
        registration,
    } = interrupt::spawn_group(command, policy, first_signal)?;
    let foreground = Foreground {
        tty: terminal,
        group,
    };
    let job = (|| -> anyhow::Result<_> {
        foreground.handoff()?;
        // A stopped process can hold a pipe open while the caller waits for EOF.
        thread::scope(|scope| {
            let (done, finished) = mpsc::channel();
            let graceful_eof = matches!(mode, ChildMode::Transaction(_));
            let monitored = &foreground;
            let monitor = thread::Builder::new().spawn_scoped(scope, move || {
                monitored
                    .wait(mode, finished)
                    .inspect_err(|_| monitored.group.signal(Signal::SIGKILL))
            })?;
            let result = interact(&mut child, &foreground);
            // A transaction closes stdin on error so Git sees EOF and can release its locks.
            // Lost output pipes, in contrast, can leave a writer blocked forever.
            if result.is_err() && !graceful_eof {
                foreground.group.signal(Signal::SIGKILL);
            }
            drop(done);
            let monitored = monitor.join().expect("waiting for a child does not panic");
            Ok((result, monitored))
        })
    })()
    .inspect_err(|_| foreground.group.signal(Signal::SIGKILL))
    .and_then(|(result, monitored)| {
        let ((), value) = join_results(monitored, result, None)?;
        Ok(value)
    });
    drop(registration);
    let status = child.wait();
    let restored = if foreground.tty.is_some() {
        let restored = foreground.restore();
        if let Ok(status) = &status
            && status.signal() == Some(Signal::SIGINT as i32)
        {
            interrupt::record_child_sigint();
        }
        restored
    } else {
        Ok(())
    };
    let (job, status) = with_cleanup(
        child_result(job, status),
        restored,
        "Could not restore terminal control",
    )?;
    Ok((status, job))
}

#[cfg(windows)]
fn run(command: &mut Command) -> anyhow::Result<Output> {
    use shared_child::SharedChild;

    check_interrupted()?;
    let child = Arc::new(SharedChild::spawn(command)?);
    let target = child.clone();
    let _registration = InterruptRegistration::new(move || {
        let terminated = Command::new("taskkill.exe")
            .args(["/T", "/F", "/PID", &target.id().to_string()])
            .output();
        if !terminated.is_ok_and(|output| output.status.success())
            && let Err(error) = target.kill()
        {
            write_diagnostic(format_args!("Could not stop child process: {error}"));
        }
    });
    let streams = read_streams(child.take_stdout(), child.take_stderr());
    let ((stdout, stderr), status) = child_result(streams, child.wait())?;
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

#[cfg(unix)]
#[test]
fn first_interrupt_during_failure_cleanup_preserves_the_rollback_transaction() {
    use std::io::{BufRead, Write};
    if !run_in_signal_subprocess() {
        return;
    }
    let status = exchange(
        InterruptPolicy::FinishCleanup,
        &mut Command::new("/bin/cat"),
        |mut input, output, _| {
            let mut reader = io::BufReader::new(output);
            interrupt::simulate_sigterm();
            assert!(interrupted());
            writeln!(input, "commit")?;
            let mut reply = String::new();
            reader.read_line(&mut reply)?;
            assert_eq!(reply, "commit\n");
            Ok(())
        },
    )
    .unwrap();
    assert!(status.success());
}

#[cfg(unix)]
#[test]
fn a_transaction_refusal_keeps_its_own_diagnostic() {
    let error = exchange(
        InterruptPolicy::Cancellable,
        &mut Command::new("/bin/cat"),
        |_, _, _| anyhow::bail!("Destination changed; refusing replacement"),
    )
    .unwrap_err();
    assert_eq!(
        format!("{error:#}"),
        "Destination changed; refusing replacement"
    );
}

#[cfg(unix)]
#[test]
fn a_second_signal_stops_a_protected_child_inside_a_transaction() {
    use std::io::BufRead;
    use std::os::unix::process::ExitStatusExt;
    if !run_in_signal_subprocess() {
        return;
    }
    install_handler().unwrap();
    let mut outer = Command::new("/bin/bash");
    outer.args([
        "-c",
        r#"trap 'kill -INT "$PPID"; exit 0' TERM
echo ready
read -t 10 -r _"#,
    ]);
    let status = exchange(
        InterruptPolicy::Cancellable,
        &mut outer,
        |_input, output, _| {
            let mut ready = String::new();
            std::io::BufReader::new(output).read_line(&mut ready)?;
            assert_eq!(ready, "ready\n");
            let inner = protected_output(
                Command::new("/bin/sh").args(["-c", r#"kill -TERM "$PPID"; exec sleep 10"#]),
            )?;
            assert_eq!(inner.status.signal(), Some(signal_hook::consts::SIGKILL));
            Ok(())
        },
    )
    .unwrap();
    assert!(status.success() || status.signal() == Some(signal_hook::consts::SIGKILL));
    assert_eq!(interruption(), Some(("SIGINT", 130)));
}

#[cfg(target_os = "linux")]
#[test]
fn an_orphaned_session_restores_the_foreground_after_exit_and_suspension() {
    run_terminal_session("orphan");
}

#[cfg(target_os = "linux")]
#[test]
fn shell_jobs_restore_the_foreground_after_exit_and_suspension() {
    run_terminal_session("shell");
}

#[cfg(all(test, target_os = "linux"))]
fn run_terminal_session(leader_role: &str) {
    use nix::unistd::{getpgrp, setsid, tcgetpgrp, ttyname};
    const TTY: &str = "WORKTREE_ADD_TEST_TTY";
    const ROLE: &str = "WORKTREE_ADD_TEST_TTY_ROLE";
    use nix::sys::signal::{Signal, kill};
    use rustix::process::{Pid, WaitId, WaitIdOptions, waitid};
    use std::os::unix::process::CommandExt;

    let launch = || {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.args(["--exact", thread::current().name().unwrap()]);
        command
    };
    let wait = |mut job: std::process::Child, should_stop: bool| {
        let pid = Pid::from_child(&job);
        let (send, receive) = mpsc::channel();
        let monitor = thread::spawn(move || {
            let options = WaitIdOptions::EXITED | WaitIdOptions::STOPPED | WaitIdOptions::NOWAIT;
            let event = rustix::io::retry_on_intr(|| waitid(WaitId::Pid(pid), options));
            send.send(event.map(|event| event.and_then(|event| event.stopping_signal())))
                .unwrap();
        });
        let stopped = receive.recv_timeout(std::time::Duration::from_secs(10));
        if !matches!(stopped, Ok(Ok(actual)) if actual == should_stop.then_some(Signal::SIGTSTP as i32))
        {
            job.kill().unwrap();
            panic!(
                "expected stopped={should_stop}: {stopped:?}, {:?}",
                job.wait()
            );
        }
        monitor.join().unwrap();
        if should_stop {
            kill(
                nix::unistd::Pid::from_raw(pid.as_raw_nonzero().get()),
                Signal::SIGCONT,
            )
            .unwrap();
        }
        assert!(job.wait().unwrap().success());
    };
    let Some(path) = std::env::var_os(TTY) else {
        let pty = nix::pty::openpty(None, None).unwrap();
        let job = launch()
            .env(TTY, ttyname(&pty.slave).unwrap())
            .env(ROLE, leader_role)
            .spawn()
            .unwrap();
        wait(job, false);
        return;
    };
    let role = std::env::var(ROLE).unwrap();
    if role == "background" {
        let tty = std::fs::File::open(path).unwrap();
        let shell = tcgetpgrp(&tty).unwrap();
        assert_ne!(shell, getpgrp());
        let error =
            status(Command::new("/bin/sh").args(["-c", "read answer </dev/tty"])).unwrap_err();
        assert!(error.to_string().contains("foreground"), "{error}");
        assert_eq!(tcgetpgrp(&tty).unwrap(), shell);
        return;
    }
    if role == "job" {
        io::stdin().read_exact(&mut [0]).unwrap();
    } else {
        setsid().unwrap();
    }
    let tty = std::fs::File::open(path).unwrap();
    if role == "shell" {
        use std::io::Write;
        wait(
            launch()
                .env(ROLE, "background")
                .process_group(0)
                .spawn()
                .unwrap(),
            false,
        );
        let mut job = launch()
            .env(ROLE, "job")
            .stderr(
                std::fs::OpenOptions::new()
                    .write(true)
                    .open(std::env::var_os(TTY).unwrap())
                    .unwrap(),
            )
            .stdin(Stdio::piped())
            .process_group(0)
            .spawn()
            .unwrap();
        let group = nix::unistd::Pid::from_raw(Pid::from_child(&job).as_raw_nonzero().get());
        nix::unistd::tcsetpgrp(&tty, group).unwrap();
        job.stdin.take().unwrap().write_all(b"x").unwrap();
        wait(job, true);
        return;
    }
    let parent = getpgrp();
    assert_eq!(tcgetpgrp(&tty).unwrap(), parent);
    if role == "job" {
        use nix::sys::termios::{LocalFlags, SetArg, tcgetattr, tcsetattr};
        let original = tcgetattr(&tty).unwrap();
        let mut options = original.clone();
        options.local_flags.insert(LocalFlags::TOSTOP);
        tcsetattr(&tty, SetArg::TCSANOW, &options).unwrap();
        let status = exchange(
            InterruptPolicy::Cancellable,
            Command::new("/bin/sh").args(["-c", "read start && echo hook >&2"]),
            |mut input, _, _| {
                use std::io::Write;
                report_during_handoff(format_args!("transaction diagnostic"));
                writeln!(input, "start")?;
                Ok(())
            },
        )
        .unwrap();
        tcsetattr(&tty, SetArg::TCSANOW, &original).unwrap();
        assert!(status.success());
        assert_eq!(tcgetpgrp(&tty).unwrap(), parent);
    }
    for transaction in [InterruptPolicy::Cancellable, InterruptPolicy::FinishCleanup] {
        let status = exchange(
            transaction,
            &mut Command::new("/bin/cat"),
            |input, _, foreground| {
                let group = tcgetpgrp(&tty).unwrap();
                assert_ne!(group, parent);
                foreground.while_prepared(|| {
                    assert_eq!(tcgetpgrp(&tty).unwrap(), parent);
                    Ok(())
                })?;
                assert_eq!(tcgetpgrp(&tty).unwrap(), group);
                drop(input);
                Ok(())
            },
        )
        .unwrap();
        assert!(status.success());
        assert_eq!(tcgetpgrp(&tty).unwrap(), parent);
    }
    let stopped = probe(Command::new("/bin/sh").args(["-c", "read value </dev/tty"])).unwrap_err();
    assert!(
        stopped.to_string().contains("noninteractive probe"),
        "{stopped}"
    );
    assert_eq!(tcgetpgrp(&tty).unwrap(), parent);
    let error =
        protected_output(Command::new("/bin/sh").args(["-c", "read value </dev/tty"])).unwrap_err();
    assert!(
        error.to_string().contains("noninteractive command"),
        "{error}"
    );
    assert_eq!(tcgetpgrp(&tty).unwrap(), parent);
    let probe = output(Command::new("/bin/sh").args(["-c", "exit 130"])).unwrap();
    assert_eq!(probe.status.code(), Some(130));
    assert!(!interrupted());

    // The input handshake lets the parent hand off the terminal before the stop.
    let resumed = exchange(
        InterruptPolicy::Cancellable,
        Command::new("/bin/sh").args(["-c", "read start && kill -TSTP $$ && echo resumed"]),
        |mut input, mut output, _| {
            use std::io::Write;
            writeln!(input, "start")?;
            let mut reply = String::new();
            output.read_to_string(&mut reply)?;
            assert_eq!(reply, "resumed\n");
            Ok(())
        },
    )
    .unwrap();
    assert!(resumed.success());
    assert_eq!(tcgetpgrp(&tty).unwrap(), parent);
    let (result, ()) = with_group(
        Command::new("/bin/cat").stdin(Stdio::null()),
        ChildMode::Probe,
        |_, _| {
            assert_eq!(tcgetpgrp(&tty).unwrap(), parent);
            Ok(())
        },
    )
    .unwrap();
    assert!(result.success());
}

#[cfg(unix)]
#[test]
fn a_prepared_transaction_requires_a_live_child_without_a_terminal() {
    use rustix::process::{WaitId, WaitIdOptions, waitid};
    let mut git = Command::new("/usr/bin/true").spawn().unwrap();
    let foreground = Foreground {
        tty: None,
        group: Arc::new(interrupt::ProcessGroup::new(&git)),
    };
    let transaction = TransactionChild {
        foreground: &foreground,
    };
    let options = WaitIdOptions::EXITED | WaitIdOptions::NOWAIT;
    rustix::io::retry_on_intr(|| waitid(WaitId::Pid(foreground.group.pid), options)).unwrap();
    let result: anyhow::Result<()> =
        transaction.while_prepared(|| panic!("reservation already lost"));
    assert!(git.wait().unwrap().success());
    assert!(result.unwrap_err().to_string().contains("Git exited"));
}

#[cfg(unix)]
#[test]
fn cancelled_commands_do_not_leave_a_descendant_holding_the_output_pipe() {
    if !run_in_signal_subprocess() {
        return;
    }
    install_handler().unwrap();
    let result = probe(Command::new("/bin/sh").args([
        "-c",
        r#"
cli=$PPID
trap 'exit 0' TERM
(trap '' TERM; kill -TERM "$cli"; sleep 10; echo leaked) &
wait
"#,
    ]))
    .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert!(result.stdout.is_empty(), "{result:?}");
    assert_eq!(interruption(), Some(("SIGTERM", 143)));
}

#[cfg(unix)]
#[test]
fn a_stopped_probe_reports_a_noninteractive_probe_error() {
    let error = probe(Command::new("/bin/sh").args(["-c", "kill -STOP $$"])).unwrap_err();
    assert!(
        error.to_string().contains("noninteractive probe"),
        "{error}"
    );
}

#[cfg(unix)]
#[test]
fn a_stopped_protected_child_does_not_block_pipe_collection() {
    let error =
        protected_output(Command::new("/bin/sh").args(["-c", "kill -STOP $$"])).unwrap_err();
    assert!(
        error.to_string().contains("noninteractive command"),
        "{error}"
    );
}

#[cfg(unix)]
#[test]
fn cancellation_stops_descendants_even_without_captured_pipes() {
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;
    if !run_in_signal_subprocess() {
        return;
    }
    install_handler().unwrap();
    let (mut reader, writer) = UnixStream::pair().unwrap();
    reader
        .set_read_timeout(Some(std::time::Duration::from_secs(5)))
        .unwrap();
    let result = status(Command::new("/bin/sh").stdout(OwnedFd::from(writer)).args([
        "-c",
        r#"
cli=$PPID
trap 'exit 0' TERM
(trap '' TERM; kill -TERM "$cli"; exec sleep 10) &
wait
"#,
    ]))
    .unwrap();
    assert!(result.success(), "{result:?}");
    assert_eq!(reader.read(&mut [0]).unwrap(), 0);
    assert_eq!(interruption(), Some(("SIGTERM", 143)));
}

#[cfg(unix)]
#[test]
fn cancellation_resumes_a_stopped_command_to_deliver_termination() {
    use nix::sys::signal::Signal;
    use rustix::process::{WaitId, WaitIdOptions, waitid};
    use std::os::unix::process::CommandExt;

    let child = Command::new("/bin/sh")
        .args([
            "-c",
            r#"
trap 'echo cleaned; exit 0' TERM
kill -STOP $$
exec sleep 10
"#,
        ])
        .stdout(Stdio::piped())
        .process_group(0)
        .spawn()
        .unwrap();
    let foreground = Foreground {
        tty: None,
        group: Arc::new(interrupt::ProcessGroup::new(&child)),
    };
    let options = WaitIdOptions::STOPPED | WaitIdOptions::EXITED | WaitIdOptions::NOWAIT;
    let event = rustix::io::retry_on_intr(|| waitid(WaitId::Pid(foreground.group.pid), options))
        .unwrap()
        .unwrap();
    let reported_exit = foreground.group.exited();
    foreground.group.cancel(Signal::SIGTERM);
    let result = child.wait_with_output().unwrap();
    assert_eq!(event.stopping_signal(), Some(Signal::SIGSTOP as i32));
    assert!(!reported_exit.unwrap());
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"cleaned\n");
}
