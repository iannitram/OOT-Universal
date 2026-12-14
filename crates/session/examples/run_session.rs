//! Test helper: runs one Continue session against a local-only save backend.
//! Usage: `run_session <data home> <state home> <runtime executable>`.
//! The kill test starts it, then kills it while the fake runtime runs.

#[cfg(target_os = "linux")]
fn main() {
    use oot_contracts::continue_session::ContinueSession;
    use oot_contracts::relink_invocation::RuntimeInvocation;
    use oot_contracts::RuntimeLaunchConfig;
    use oot_platform_support::linux_launch::ScopeOptions;
    use oot_platform_support::linux_paths::resolve_linux_save_layout;
    use oot_saves::{BackupLimits, LocalOnlyBackend};
    use oot_session::{run_continue, SessionRequest};
    use std::path::PathBuf;
    use std::sync::atomic::AtomicBool;

    let mut args = std::env::args_os().skip(1);
    let data = PathBuf::from(args.next().expect("data home"));
    let state = PathBuf::from(args.next().expect("state home"));
    let runtime = PathBuf::from(args.next().expect("runtime"));
    let layout = resolve_linux_save_layout(Some(data.as_os_str()), Some(state.as_os_str()), None)
        .expect("layout");
    layout.ensure_layout().expect("ensure layout");
    let invocation =
        RuntimeInvocation::new(&RuntimeLaunchConfig::default(), &runtime, &layout.saves)
            .expect("invocation");
    let cancel = AtomicBool::new(false);
    let report = run_continue(
        &SessionRequest {
            layout: &layout,
            invocation: &invocation,
            scope: &ScopeOptions::default(),
            limits: BackupLimits::default(),
            cancel: &cancel,
        },
        &mut LocalOnlyBackend::new(BackupLimits::default()),
        &mut ContinueSession::new(),
    );
    std::process::exit(if report.error.is_none() { 0 } else { 1 });
}

#[cfg(not(target_os = "linux"))]
fn main() {}
