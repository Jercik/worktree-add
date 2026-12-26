use std::io::{self, Read};
use std::process::{ChildStderr, ChildStdout, Command, ExitStatus, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError, mpsc};
use std::thread;

use crate::logger::write_diagnostic;

static INTERRUPTED: AtomicBool = AtomicBool::new(false);
type Cancel = Box<dyn FnOnce() + Send>;

static ON_INTERRUPT: Mutex<Option<Cancel>> = Mutex::new(None);

// One `Option` cannot be left half-updated, so a poisoned lock is still usable.
fn on_interrupt() -> MutexGuard<'static, Option<Cancel>> {
    ON_INTERRUPT.lock().unwrap_or_else(PoisonError::into_inner)
}

fn cancel_active_wait() {
    if let Some(cancel) = on_interrupt().take() {
        cancel();
    }
}

#[cfg(unix)]
pub fn install_handler() -> anyhow::Result<()> {
    use signal_hook::{consts::SIGINT, flag, iterator::Signals};

    // Record SIGINT before resuming the interrupted thread: a child that signals
    // us just before exiting can finish before the cancellation worker is scheduled.
    flag::register_conditional_shutdown(SIGINT, 130, &INTERRUPTED)?;
    flag::register(SIGINT, &INTERRUPTED)?;
    let mut signals = Signals::new([SIGINT])?;
    thread::Builder::new().spawn(move || {
        if signals.forever().next().is_some() {
            cancel_active_wait();
        }
    })?;
    Ok(())
}

#[cfg(windows)]
pub fn install_handler() -> anyhow::Result<()> {
    ctrlc::set_handler(|| {
        if INTERRUPTED.swap(true, Ordering::SeqCst) {
            std::process::exit(130);
        }
        cancel_active_wait();
    })?;
    Ok(())
}

pub fn interrupted() -> bool {
    INTERRUPTED.load(Ordering::SeqCst)
}

fn interrupt_error() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "Received SIGINT. Aborting.")
}

pub fn check_interrupted() -> anyhow::Result<()> {
    if interrupted() {
        return Err(interrupt_error().into());
    }
    Ok(())
}

struct InterruptRegistration;

impl InterruptRegistration {
    fn new(cancel: impl FnOnce() + Send + 'static) -> Self {
        let mut current = on_interrupt();
        if interrupted() {
            cancel();
        } else {
            *current = Some(Box::new(cancel));
        }
        Self
    }
}

impl Drop for InterruptRegistration {
    fn drop(&mut self) {
        on_interrupt().take();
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

pub fn output(command: &mut Command) -> io::Result<Output> {
    run(command.stdout(Stdio::piped()).stderr(Stdio::piped()))
}

pub fn status(command: &mut Command) -> io::Result<ExitStatus> {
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
            let stderr = scope.spawn(|| read_all(stderr));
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
fn run(command: &mut Command) -> io::Result<Output> {
    use nix::sys::signal::{SigSet, SigmaskHow, Signal, killpg};
    use nix::unistd::{Pid, getpgrp, tcgetpgrp, tcsetpgrp};
    use rustix::process::{WaitId, WaitIdOptions, waitid};
    use std::os::unix::process::{CommandExt, ExitStatusExt};

    if interrupted() {
        return Err(interrupt_error());
    }
    let stdin = io::stdin();
    let parent = getpgrp();
    let foreground = tcgetpgrp(&stdin).ok() == Some(parent);
    let mut child = command.process_group(0).spawn()?;
    let pid = rustix::process::Pid::from_child(&child);
    let group = Pid::from_raw(pid.as_raw_nonzero().get());
    let stop_group = move || {
        if let Err(error) = killpg(group, Signal::SIGKILL)
            && error != nix::errno::Errno::ESRCH
        {
            write_diagnostic(format_args!(
                "Could not stop child process group {group}: {error}"
            ));
        }
    };
    let registration = InterruptRegistration::new(stop_group);
    let wait_exit = |options| {
        rustix::io::retry_on_intr(|| {
            waitid(
                WaitId::Pid(pid),
                WaitIdOptions::EXITED | WaitIdOptions::NOWAIT | options,
            )
        })
    };
    let job = (|| -> io::Result<_> {
        if foreground {
            // Resume a child that tried to read before the handoff. On macOS,
            // SIGCONT can fail with EPERM when the child already exited.
            let handoff = tcsetpgrp(&stdin, group).and_then(|()| killpg(group, Signal::SIGCONT));
            if let Err(error) = handoff
                && wait_exit(WaitIdOptions::NOHANG)?.is_none()
            {
                return Err(error.into());
            }
        }
        let streams = read_streams(child.stdout.take(), child.stderr.take())?;
        // Reaping now could let cancellation signal an unrelated group that reused the leader's PID.
        wait_exit(WaitIdOptions::empty())?;
        Ok(streams)
    })();
    if job.is_err() {
        stop_group();
    }
    drop(registration);
    let status = child.wait()?;
    if foreground {
        let mask = SigSet::from(Signal::SIGTTOU).thread_swap_mask(SigmaskHow::SIG_BLOCK)?;
        let restored = tcsetpgrp(stdin, parent);
        mask.thread_set_mask()?;
        restored?;
        if status.signal() == Some(Signal::SIGINT as i32) || status.code() == Some(130) {
            INTERRUPTED.store(true, Ordering::SeqCst);
        }
    }
    let (stdout, stderr) = job?;
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

#[cfg(windows)]
fn run(command: &mut Command) -> io::Result<Output> {
    use shared_child::SharedChild;
    use std::sync::Arc;

    if interrupted() {
        return Err(interrupt_error());
    }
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
    let status = child.wait()?;
    let (stdout, stderr) = streams?;
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}
