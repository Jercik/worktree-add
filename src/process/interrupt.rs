use crate::logger::write_diagnostic;
use std::collections::BTreeMap;
use std::io;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
#[cfg(all(test, unix))]
use std::{process::Command, sync::mpsc};

#[cfg(windows)]
use std::sync::atomic::AtomicBool;
#[cfg(unix)]
use std::sync::atomic::AtomicUsize;

#[cfg(unix)]
struct HandledSignal {
    number: i32,
    name: &'static str,
}

#[cfg(unix)]
impl HandledSignal {
    const fn new(number: i32, name: &'static str) -> Self {
        assert!(number > 0 && number <= 127);
        Self { number, name }
    }

    fn flag_value(&self) -> usize {
        self.number as usize
    }
}

#[cfg(unix)]
const INTERRUPT: HandledSignal = HandledSignal::new(signal_hook::consts::SIGINT, "SIGINT");
#[cfg(unix)]
const TERMINATE: HandledSignal = HandledSignal::new(signal_hook::consts::SIGTERM, "SIGTERM");
#[cfg(unix)]
const HANDLED_SIGNALS: &[HandledSignal] = &[INTERRUPT, TERMINATE];

#[cfg(unix)]
const NONE: usize = 0;
#[cfg(unix)]
static RECORDED: AtomicUsize = AtomicUsize::new(NONE);
#[cfg(windows)]
static RECORDED: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
pub fn install_handler() -> anyhow::Result<()> {
    use signal_hook::{flag, iterator::Signals};
    for signal in HANDLED_SIGNALS {
        flag::register_usize(signal.number, &RECORDED, signal.flag_value())?;
    }
    let mut signals = Signals::new(HANDLED_SIGNALS.iter().map(|signal| signal.number))?;
    std::thread::Builder::new().spawn(move || {
        for _ in signals.forever() {
            cancel_active_wait();
        }
    })?;
    Ok(())
}

#[cfg(windows)]
const CTRL_C: (&str, u8) = ("SIGINT", 130);

#[cfg(windows)]
pub fn install_handler() -> anyhow::Result<()> {
    ctrlc::set_handler(|| {
        if RECORDED.swap(true, Ordering::SeqCst) {
            std::process::exit(CTRL_C.1.into());
        }
        cancel_active_wait();
    })?;
    Ok(())
}

#[cfg(unix)]
pub(super) fn record_child_sigint() {
    let mut state = on_interrupt();
    if RECORDED
        .compare_exchange(
            NONE,
            INTERRUPT.flag_value(),
            Ordering::SeqCst,
            Ordering::SeqCst,
        )
        .is_ok()
    {
        state.handled = state.handled.saturating_add(1);
    }
}

pub fn interrupted() -> bool {
    interruption().is_some()
}

#[cfg(windows)]
pub fn interruption() -> Option<(&'static str, u8)> {
    RECORDED.load(Ordering::SeqCst).then_some(CTRL_C)
}

#[cfg(unix)]
pub fn interruption() -> Option<(&'static str, u8)> {
    let value = RECORDED.load(Ordering::SeqCst);
    HANDLED_SIGNALS
        .iter()
        .find(|signal| signal.flag_value() == value)
        .map(|signal| (signal.name, (128 + signal.number) as u8))
}

type Cancel = Box<dyn FnMut() + Send>;
struct Handler {
    cancel: Mutex<Option<Cancel>>,
}
impl Handler {
    fn dispatch(&self) {
        let mut slot = self.cancel.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(cancel) = slot.as_mut() {
            cancel();
        }
    }
    fn disarm(&self) {
        let mut slot = self.cancel.lock().unwrap_or_else(PoisonError::into_inner);
        *slot = None;
    }
}
struct Interrupts {
    handled: u8,
    next_id: usize,
    pending: BTreeMap<usize, Arc<Handler>>,
}
static ON_INTERRUPT: Mutex<Interrupts> = Mutex::new(Interrupts {
    handled: 0,
    next_id: 0,
    pending: BTreeMap::new(),
});

fn on_interrupt() -> MutexGuard<'static, Interrupts> {
    ON_INTERRUPT.lock().unwrap_or_else(PoisonError::into_inner)
}

// Never block SIGTTOU across spawn: a foreground hook must inherit normal job control.
pub(super) fn during_handoff(action: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    #[cfg(unix)]
    use nix::sys::signal::{SigSet, SigmaskHow, Signal};
    #[cfg(unix)]
    let previous = SigSet::from(Signal::SIGTTOU).thread_swap_mask(SigmaskHow::SIG_BLOCK)?;
    let result = action();
    #[cfg(unix)]
    let result = crate::failure::with_io_cleanup(
        result,
        previous.thread_set_mask(),
        "Signal mask restoration failed",
    );
    result
}

pub(super) fn report_during_handoff(message: std::fmt::Arguments<'_>) {
    #[expect(
        clippy::let_underscore_must_use,
        reason = "A failed diagnostic must not block child cancellation"
    )]
    let _ = during_handoff(|| {
        write_diagnostic(message);
        Ok(())
    });
}

fn cancel_active_wait() {
    let mut state = on_interrupt();
    // Allow cleanup and escalation before forcing exit: even KILL cannot close a pipe
    // inherited by a child outside the group.
    #[cfg(unix)]
    if (state.handled >= 3 || (state.pending.is_empty() && state.handled != 0))
        && let Some((_, code)) = interruption()
    {
        signal_hook::low_level::exit(code.into());
    }
    state.handled = state.handled.saturating_add(1);
    let pending: Vec<_> = state.pending.values().cloned().collect();
    drop(state);
    let Some((first, others)) = pending.split_first() else {
        return;
    };
    thread::scope(|scope| {
        for handler in others {
            if let Err(error) = thread::Builder::new().spawn_scoped(scope, || handler.dispatch()) {
                report_during_handoff(format_args!(
                    "Cannot dispatch child cancellation concurrently: {error}"
                ));
                handler.dispatch();
            }
        }
        first.dispatch();
    });
}

#[derive(Debug)]
struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str("operation cancelled")
    }
}

impl std::error::Error for Cancelled {}

fn interruption_details(error: &anyhow::Error) -> String {
    crate::failure::diagnostic_without(error, &|cause| cause.is::<Cancelled>())
}

pub fn report_interrupted(error: &anyhow::Error) {
    let details = interruption_details(error);
    if !details.is_empty() {
        write_diagnostic(format_args!("{details}"));
    }
}

#[test]
fn interrupted_cleanup_reports_the_recovery_path_without_the_cancellation() {
    let error = crate::failure::with_cleanup(
        Err::<(), _>(interrupt_error().into()),
        Err::<(), _>(anyhow::anyhow!("Inspect staging/tree")),
        "Cleanup failed",
    )
    .unwrap_err();
    assert_eq!(
        interruption_details(&error),
        "Cleanup failed: Inspect staging/tree"
    );
}

#[test]
fn failed_mask_restoration_preserves_the_interrupt_kind_and_reports_the_restore_error() {
    let error = crate::failure::with_io_cleanup(
        Err(interrupt_error()),
        Err(io::Error::other("denied")),
        "Signal mask restoration failed",
    )
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);
    assert_eq!(
        interruption_details(&error.into()),
        "Signal mask restoration failed: denied"
    );
}

#[test]
fn an_interrupted_cleanup_alone_does_not_leave_an_empty_label() {
    let error = crate::failure::with_io_cleanup(
        Ok(()),
        Err(interrupt_error()),
        "Signal mask restoration failed",
    )
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);
    assert_eq!(interruption_details(&error.into()), "");
}

pub(super) fn interrupt_error() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, Cancelled)
}

pub fn check_interrupted() -> anyhow::Result<()> {
    if interrupted() {
        return Err(interrupt_error().into());
    }
    Ok(())
}

#[cfg(unix)]
pub(super) struct ProcessGroup {
    pub(super) pid: rustix::process::Pid,
    cancelled: std::sync::atomic::AtomicBool,
}

#[cfg(unix)]
impl ProcessGroup {
    pub(super) fn new(child: &std::process::Child) -> Self {
        Self {
            pid: rustix::process::Pid::from_child(child),
            cancelled: false.into(),
        }
    }

    pub(super) fn pgid(&self) -> nix::unistd::Pid {
        nix::unistd::Pid::from_raw(self.pid.as_raw_nonzero().get())
    }

    pub(super) fn exited(&self) -> io::Result<bool> {
        use rustix::process::{WaitId, WaitIdOptions, waitid};
        let options = WaitIdOptions::EXITED | WaitIdOptions::NOWAIT | WaitIdOptions::NOHANG;
        // On macOS, even an EXITED-only query can report a stopped child.
        Ok(
            rustix::io::retry_on_intr(|| waitid(WaitId::Pid(self.pid), options))?
                .is_some_and(|event| event.exited() || event.killed() || event.dumped()),
        )
    }

    pub(super) fn signal(&self, signal: nix::sys::signal::Signal) {
        use nix::errno::Errno;
        let group = self.pgid();
        if let Err(error) = nix::sys::signal::killpg(group, signal)
            && !matches!(error, Errno::ESRCH)
            && !(error == Errno::EPERM && matches!(self.exited(), Ok(true)))
        {
            report_during_handoff(format_args!(
                "Could not send {signal} to child process group {group}: {error}"
            ));
        }
    }

    pub(super) fn cancel(&self, first: nix::sys::signal::Signal) {
        use nix::sys::signal::Signal;
        if self.cancelled.swap(true, Ordering::SeqCst)
            || first == Signal::SIGKILL
            || matches!(self.exited(), Ok(true))
        {
            self.signal(Signal::SIGKILL);
        } else {
            self.signal(first);
            self.signal(Signal::SIGCONT);
        }
    }

    pub(super) fn cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

#[cfg(unix)]
pub(super) struct SpawnedGroup {
    pub(super) child: std::process::Child,
    pub(super) group: Arc<ProcessGroup>,
    pub(super) registration: InterruptRegistration,
}

#[cfg(unix)]
pub(super) fn spawn_group(
    command: &mut std::process::Command,
    policy: InterruptPolicy,
    first_signal: nix::sys::signal::Signal,
) -> io::Result<SpawnedGroup> {
    use std::os::unix::process::CommandExt;

    // A child can signal us before spawn returns. Dispatch only once its group is registered.
    let state = on_interrupt();
    let child = command.process_group(0).spawn()?;
    let group = Arc::new(ProcessGroup::new(&child));
    let target = group.clone();
    let registration =
        InterruptRegistration::register(state, move || target.cancel(first_signal), policy);
    Ok(SpawnedGroup {
        child,
        group,
        registration,
    })
}

pub(super) struct InterruptRegistration(usize);

impl InterruptRegistration {
    pub(super) fn new(cancel: impl FnMut() + Send + 'static) -> Self {
        Self::register(on_interrupt(), cancel, InterruptPolicy::Cancellable)
    }

    fn register(
        mut state: MutexGuard<'_, Interrupts>,
        mut cancel: impl FnMut() + Send + 'static,
        policy: InterruptPolicy,
    ) -> InterruptRegistration {
        let protected = matches!(policy, InterruptPolicy::FinishCleanup);
        let already_signalled = interrupted();
        // A delayed dispatch of the same signal must not interrupt protected cleanup
        // or repeat cancel() below and escalate to SIGKILL.
        let mut skip_first = state.handled == 0 && (protected || already_signalled);
        let id = state.next_id;
        state.next_id = id.checked_add(1).expect("too many interrupt handlers");
        let handler = Arc::new(Handler {
            cancel: Mutex::new(None),
        });
        let mut slot = handler
            .cancel
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        state.pending.insert(id, handler.clone());
        drop(state);
        if already_signalled && !protected {
            cancel();
        }
        *slot = Some(Box::new(move || {
            if skip_first {
                skip_first = false;
            } else {
                cancel();
            }
        }));
        InterruptRegistration(id)
    }
}

impl Drop for InterruptRegistration {
    fn drop(&mut self) {
        let handler = on_interrupt()
            .pending
            .remove(&self.0)
            .expect("interrupt handler is registered");
        // Finish any callback already in flight and disarm snapshots before the child can be reaped.
        handler.disarm();
    }
}

#[derive(Clone, Copy)]
pub enum InterruptPolicy {
    Cancellable,
    FinishCleanup,
}

impl InterruptPolicy {
    pub fn check(self) -> anyhow::Result<()> {
        match self {
            Self::Cancellable => check_interrupted(),
            Self::FinishCleanup => Ok(()),
        }
    }
}

#[cfg(all(unix, test))]
pub(super) fn simulate_sigterm() {
    RECORDED.store(TERMINATE.flag_value(), Ordering::SeqCst);
    cancel_active_wait();
}

#[cfg(all(unix, test))]
pub(super) fn run_in_signal_subprocess() -> bool {
    const CHILD: &str = "WORKTREE_ADD_TEST_ISOLATED_SIGNALS";
    if std::env::var_os(CHILD).is_some() {
        return true;
    }
    let result = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", thread::current().name().unwrap()])
        .env(CHILD, "1")
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    false
}

#[cfg(unix)]
#[test]
fn finishing_an_earlier_child_does_not_remove_a_later_cancellation_handler() {
    if !run_in_signal_subprocess() {
        return;
    }
    let (sender, receiver) = mpsc::channel();
    let first = InterruptRegistration::new(|| panic!("cancelled finished child"));
    let second = InterruptRegistration::new(move || sender.send(()).unwrap());
    drop(first);
    simulate_sigterm();
    receiver.try_recv().unwrap();
    drop(second);
    assert!(on_interrupt().pending.is_empty());
}

#[cfg(unix)]
#[test]
fn interrupt_snapshots_do_not_hold_the_registry_or_reactivate_finished_handlers() {
    if !run_in_signal_subprocess() {
        return;
    }
    let (sender, receiver) = mpsc::channel();
    let registration = InterruptRegistration::new(move || {
        sender.send(ON_INTERRUPT.try_lock().is_ok()).unwrap();
    });
    let stale = on_interrupt().pending[&registration.0].clone();
    simulate_sigterm();
    assert_eq!(receiver.try_recv(), Ok(true));
    drop(registration);
    stale.dispatch();
    assert!(receiver.try_recv().is_err());
}

#[cfg(unix)]
#[test]
fn a_further_signal_exits_even_when_a_cancelled_wait_is_still_registered() {
    const CHILD: &str = "WORKTREE_ADD_TEST_STUCK_WAIT";
    if std::env::var_os(CHILD).is_none() {
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", thread::current().name().unwrap()])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(143), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("third signal dispatched"),
            "{output:?}"
        );
        return;
    }
    let (writer, reader) = mpsc::channel();
    let _registration = InterruptRegistration::register(
        on_interrupt(),
        move || writer.send(()).unwrap(),
        InterruptPolicy::FinishCleanup,
    );
    simulate_sigterm();
    assert!(reader.try_recv().is_err());
    simulate_sigterm();
    reader.try_recv().unwrap();
    simulate_sigterm();
    reader.try_recv().unwrap();
    // `println!` is captured by the test harness and would be lost on exit.
    let mut stdout = io::stdout();
    io::Write::write_all(&mut stdout, b"third signal dispatched\n").unwrap();
    io::Write::flush(&mut stdout).unwrap();
    simulate_sigterm();
    panic!("still waiting after force exit");
}
