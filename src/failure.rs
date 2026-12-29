#[derive(Debug)]
struct Failure {
    primary: Option<anyhow::Error>,
    secondary: anyhow::Error,
    label: Option<String>,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn combine(
    primary: anyhow::Error,
    secondary: anyhow::Error,
    label: impl Into<String>,
) -> anyhow::Error {
    Failure::new(Some(primary), secondary, Some(label.into())).into()
}

impl Failure {
    fn new(
        primary: Option<anyhow::Error>,
        secondary: anyhow::Error,
        label: Option<String>,
    ) -> Self {
        Self {
            primary,
            secondary,
            label,
        }
    }

    fn into_report(self) -> anyhow::Error {
        if self.primary.is_none() && self.label.is_none() {
            return self.secondary;
        }
        self.into()
    }

    fn message(&self, render: impl Fn(&anyhow::Error) -> String) -> String {
        let primary = self.primary.as_ref().map(&render).unwrap_or_default();
        let secondary = render(&self.secondary);
        if secondary.is_empty() {
            return primary;
        }
        let separator = if primary.is_empty() { "" } else { "\n" };
        match &self.label {
            Some(label) => format!("{primary}{separator}{label}: {secondary}"),
            None => format!("{primary}{separator}{secondary}"),
        }
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(&self.message(|error| format!("{error:#}")))
    }
}

impl std::error::Error for Failure {}

pub(crate) fn diagnostic_without(
    error: &anyhow::Error,
    omit: &impl Fn(&(dyn std::error::Error + 'static)) -> bool,
) -> String {
    error
        .chain()
        .filter_map(|cause| {
            if omit(cause) {
                return None;
            }
            let inner = cause
                .downcast_ref::<std::io::Error>()
                .and_then(std::io::Error::get_ref);
            if inner.is_some_and(|payload| omit(payload)) {
                return None;
            }
            let cause: &(dyn std::error::Error + 'static) = match inner {
                Some(payload) => payload,
                None => cause,
            };
            Some(match cause.downcast_ref::<Failure>() {
                Some(failure) => failure.message(|part| diagnostic_without(part, omit)),
                None => cause.to_string(),
            })
        })
        .filter(|message| !message.is_empty())
        .collect::<Vec<_>>()
        .join(": ")
}

fn pair<T, U, E>(
    primary: Result<T, E>,
    secondary: Result<U, E>,
    secondary_failed: impl FnOnce(Option<E>, E) -> E,
) -> Result<(T, U), E> {
    match (primary, secondary) {
        (first, Err(second)) => Err(secondary_failed(first.err(), second)),
        (first, Ok(second)) => Ok((first?, second)),
    }
}

pub(crate) fn join_results<'a, T, U>(
    primary: Result<T, impl Into<anyhow::Error>>,
    secondary: Result<U, impl Into<anyhow::Error>>,
    label: impl Into<Option<&'a str>>,
) -> anyhow::Result<(T, U)> {
    pair(
        primary.map_err(Into::into),
        secondary.map_err(Into::into),
        |first, second| Failure::new(first, second, label.into().map(str::to_owned)).into_report(),
    )
}

pub(crate) fn with_cleanup<'a, T>(
    action: anyhow::Result<T>,
    cleanup: Result<(), impl Into<anyhow::Error>>,
    label: impl Into<Option<&'a str>>,
) -> anyhow::Result<T> {
    join_results(action, cleanup, label).map(|(value, ())| value)
}

#[cfg(any(unix, test))]
pub(crate) fn with_io_cleanup(
    action: std::io::Result<()>,
    cleanup: Result<(), impl Into<std::io::Error>>,
    label: &str,
) -> std::io::Result<()> {
    pair(action, cleanup.map_err(Into::into), |first, second| {
        std::io::Error::new(
            first.as_ref().unwrap_or(&second).kind(),
            Failure::new(first.map(Into::into), second.into(), Some(label.into())),
        )
    })
    .map(|((), ())| ())
}

#[test]
fn terminal_errors_preserve_the_recovery_path() {
    use std::io;
    let action: anyhow::Result<()> = Err(anyhow::anyhow!("Recover tree from staging/tree"));
    let handoff = with_cleanup(
        action,
        Err(io::Error::other("busy")),
        "Terminal handoff failed",
    );
    let error = with_cleanup(
        handoff,
        Err(io::Error::other("denied")),
        "Could not restore terminal control",
    )
    .unwrap_err();
    assert_eq!(
        format!("{error:#}"),
        "Recover tree from staging/tree\nTerminal handoff failed: busy\nCould not restore terminal control: denied"
    );
}

#[test]
fn a_cleanup_failure_names_the_step_after_a_successful_action() {
    let error = with_cleanup(
        Ok(()),
        Err(anyhow::anyhow!("denied")),
        "Could not remove scratch directory",
    )
    .unwrap_err();
    assert_eq!(
        format!("{error:#}"),
        "Could not remove scratch directory: denied"
    );
}

#[test]
fn a_failed_mask_restore_keeps_its_io_kind_after_a_successful_action() {
    let error = with_io_cleanup(
        Ok(()),
        Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "denied",
        )),
        "Signal mask restoration failed",
    )
    .unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
    assert_eq!(error.to_string(), "Signal mask restoration failed: denied");
}
