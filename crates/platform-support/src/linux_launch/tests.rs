use super::*;
use std::fs;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

static SEQUENCE: AtomicU64 = AtomicU64::new(0);
// A test thread writing an executable fixture must not overlap another test's
// fork: that child can briefly inherit the write descriptor before exec closes
// it, producing ETXTBSY in the writer's otherwise valid spawn.
static FIXTURES: Mutex<()> = Mutex::new(());
const SERVICE: &str = "/user.slice/user-1000.slice/app-launcher.service";
const SCOPE: &str = "/user.slice/user-1000.slice/app-fixture.scope";

struct Fixture {
    _guard: MutexGuard<'static, ()>,
    root: PathBuf,
    marker: PathBuf,
    runner: PathBuf,
}

impl Fixture {
    fn new(prefix: &str) -> Self {
        let guard = FIXTURES.lock().unwrap_or_else(|error| error.into_inner());
        let root = std::env::temp_dir().join(format!(
            "oot-linux-launch-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        let runner = root.join("scope-runner");
        fs::write(
            &runner,
            format!(
                "#!/bin/sh\n{prefix}\nwhile [ \"$1\" != -- ]; do shift; done\nshift\nexec \"$@\"\n"
            ),
        )
        .unwrap();
        fs::set_permissions(&runner, fs::Permissions::from_mode(0o700)).unwrap();
        Self {
            _guard: guard,
            marker: root.join("target-count"),
            root,
            runner,
        }
    }

    fn spec(&self) -> LaunchSpec {
        LaunchSpec::new(
            "/bin/sh",
            [
                OsString::from("-c"),
                OsString::from("printf 'run\\n' >> \"$1\""),
                OsString::from("fixture"),
                self.marker.clone().into_os_string(),
            ],
            self.root.clone(),
        )
        .unwrap()
    }

    fn options(&self) -> ScopeOptions {
        ScopeOptions {
            systemd_run: Some(self.runner.clone()),
            handoff_timeout: Duration::from_secs(1),
            cleanup_timeout: Duration::from_secs(1),
        }
    }

    fn count(&self) -> usize {
        fs::read_to_string(&self.marker)
            .unwrap_or_default()
            .lines()
            .count()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).unwrap();
    }
}

fn group(path: &str) -> io::Result<Option<String>> {
    Ok(Some(path.to_owned()))
}

fn finish(mut launch: Launched) -> LaunchRoute {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match launch.child.try_wait().unwrap() {
            Some(status) => {
                assert!(status.success());
                return launch.route;
            }
            None if Instant::now() >= deadline => {
                launch.child.kill().unwrap();
                launch.child.wait().unwrap();
                panic!("authored target exceeded its test deadline");
            }
            None => std::thread::sleep(Duration::from_millis(2)),
        }
    }
}

#[test]
fn parses_unified_service_scope_and_hybrid_records_and_rejects_ambiguity() {
    assert_eq!(
        unified_cgroup(&format!("12:pids:/other\n0::{SERVICE}\n")).unwrap(),
        Some(SERVICE.into())
    );
    assert_eq!(unified_cgroup("1:name=systemd:/legacy\n").unwrap(), None);
    for malformed in [
        "0::relative\n",
        "0::/one\n0::/two\n",
        "0::/a/../b\n",
        "0::/bad\0path\n",
    ] {
        assert!(unified_cgroup(malformed).is_err());
    }
}

#[test]
fn direct_paths_do_not_run_scope_runner() {
    let fixture = Fixture::new("exit 91");
    let options = ScopeOptions::default();
    let mut no_cgroup = |_| -> io::Result<Option<String>> { panic!("unnecessary cgroup read") };
    let launch = spawn_with(&fixture.spec(), &options, &mut || false, &mut no_cgroup).unwrap();
    assert_eq!(finish(launch), LaunchRoute::Direct(DirectReason::NoRunner));
    assert_eq!(fixture.count(), 1);

    let launch = spawn_with(
        &fixture.spec(),
        &fixture.options(),
        &mut || false,
        &mut |_| group(SCOPE),
    )
    .unwrap();
    assert_eq!(
        finish(launch),
        LaunchRoute::Direct(DirectReason::OutsideService)
    );
    assert_eq!(fixture.count(), 2);
}

#[test]
fn successful_and_delayed_handoffs_launch_exactly_once() {
    for delayed_polls in [0, 3] {
        let fixture = Fixture::new("");
        let mut polls = 0;
        let launch = spawn_with(
            &fixture.spec(),
            &fixture.options(),
            &mut || false,
            &mut |pid| {
                if pid.is_none() {
                    return group(SERVICE);
                }
                polls += 1;
                group(if polls > delayed_polls {
                    SCOPE
                } else {
                    SERVICE
                })
            },
        )
        .unwrap();
        assert_eq!(finish(launch), LaunchRoute::Scoped);
        assert_eq!(fixture.count(), 1);
        assert!(polls > delayed_polls);
    }
}

#[test]
fn exited_and_absent_runners_fall_back_exactly_once() {
    let fixture = Fixture::new("exit 72");
    let launch = spawn_with(
        &fixture.spec(),
        &fixture.options(),
        &mut || false,
        &mut |_| group(SERVICE),
    )
    .unwrap();
    assert_eq!(
        finish(launch),
        LaunchRoute::Direct(DirectReason::RunnerExited)
    );
    assert_eq!(fixture.count(), 1);

    let mut options = fixture.options();
    options.systemd_run = Some(fixture.root.join("missing-runner"));
    let launch = spawn_with(&fixture.spec(), &options, &mut || false, &mut |_| {
        group(SERVICE)
    })
    .unwrap();
    assert_eq!(
        finish(launch),
        LaunchRoute::Direct(DirectReason::RunnerSpawnFailed)
    );
    assert_eq!(fixture.count(), 2);
}

#[test]
fn timeout_closes_permission_before_fallback_and_late_runner_cannot_exec() {
    let fixture = Fixture::new("sleep 0.2");
    let mut options = fixture.options();
    options.handoff_timeout = Duration::from_millis(40);
    let launch = spawn_with(&fixture.spec(), &options, &mut || false, &mut |_| {
        group(SERVICE)
    })
    .unwrap();
    assert_eq!(
        finish(launch),
        LaunchRoute::Direct(DirectReason::HandoffTimeout)
    );
    std::thread::sleep(Duration::from_millis(220));
    assert_eq!(fixture.count(), 1);
}

#[test]
fn closed_truncated_and_invalid_permission_never_authorizes_a_late_target() {
    for permission_bytes in [b"".as_slice(), b"go".as_slice(), b"no\n".as_slice()] {
        let fixture = Fixture::new("");
        let (input, mut permission) = UnixStream::pair().unwrap();
        let input: OwnedFd = input.into();
        let spec = fixture.spec();
        let mut command = spec.command("/bin/sh");
        command
            .args(["-c", &format!("sleep 0.03\n{GATE_SCRIPT}"), "fixture"])
            .arg(&spec.executable)
            .args(&spec.arguments)
            .stdin(Stdio::from(input));
        let mut child = command.spawn().unwrap();
        drop(command);
        permission.write_all(permission_bytes).unwrap();
        drop(permission);
        assert!(!child.wait().unwrap().success());
        assert_eq!(fixture.count(), 0);
    }
}

#[test]
fn failed_permission_write_is_a_single_fallback() {
    let fixture = Fixture::new("exec 0<&-\nprintf closed > \"$CLOSED_MARKER\"\nsleep 0.2");
    let closed = fixture.root.join("stdin-closed");
    let spec = fixture
        .spec()
        .with_environment([(
            OsString::from("CLOSED_MARKER"),
            closed.clone().into_os_string(),
        )])
        .unwrap();
    let launch = spawn_with(&spec, &fixture.options(), &mut || false, &mut |pid| {
        group(if pid.is_some() && closed.exists() {
            SCOPE
        } else {
            SERVICE
        })
    })
    .unwrap();
    assert_eq!(
        finish(launch),
        LaunchRoute::Direct(DirectReason::GateClosed)
    );
    assert_eq!(fixture.count(), 1);
}

#[test]
fn cancellation_after_escape_but_before_permission_never_launches_target() {
    use std::cell::Cell;
    let fixture = Fixture::new("");
    let escaped = Cell::new(false);
    let error = spawn_with(
        &fixture.spec(),
        &fixture.options(),
        &mut || escaped.get(),
        &mut |pid| {
            if pid.is_some() {
                escaped.set(true);
                group(SCOPE)
            } else {
                group(SERVICE)
            }
        },
    )
    .unwrap_err();
    assert!(matches!(error, LaunchError::Cancelled));
    assert_eq!(fixture.count(), 0);
}

#[test]
fn cleanup_failure_retains_runner_and_suppresses_fallback() {
    let fixture = Fixture::new("sleep 0.2");
    let error = spawn_controlled(
        &fixture.spec(),
        &fixture.options(),
        &mut || false,
        &mut |pid| {
            if pid.is_none() {
                group(SERVICE)
            } else {
                Err(io::Error::other("authored cgroup failure"))
            }
        },
        &mut |runner, _| {
            Err(LaunchError::RunnerCleanup {
                source: io::Error::new(io::ErrorKind::PermissionDenied, "authored cleanup refusal"),
                runner,
            })
        },
    )
    .unwrap_err();
    let LaunchError::RunnerCleanup { runner, .. } = error else {
        panic!("runner ownership was lost");
    };
    assert_eq!(fixture.count(), 0);
    stop_runner(runner, Duration::from_secs(1)).unwrap();
    assert_eq!(fixture.count(), 0);
}

#[test]
fn scoped_argv_and_environment_are_preserved_without_shell_interpolation() {
    let fixture = Fixture::new("");
    let literal = OsString::from("space ' quote ; $(not-a-command) $HOME");
    let spec = LaunchSpec::new(
        "/bin/sh",
        [
            OsString::from("-c"),
            OsString::from("[ \"$1\" = \"$EXPECTED\" ] || exit 42\nprintf 'run\\n' >> \"$2\""),
            OsString::from("fixture"),
            literal.clone(),
            fixture.marker.clone().into_os_string(),
        ],
        fixture.root.clone(),
    )
    .unwrap()
    .with_environment([(OsString::from("EXPECTED"), literal)])
    .unwrap();
    let launch = spawn_with(&spec, &fixture.options(), &mut || false, &mut |pid| {
        group(if pid.is_none() { SERVICE } else { SCOPE })
    })
    .unwrap();
    assert_eq!(finish(launch), LaunchRoute::Scoped);
    assert_eq!(fixture.count(), 1);
}

#[test]
fn cancellation_before_or_during_handoff_never_executes_target() {
    let fixture = Fixture::new("sleep 0.2");
    let error = spawn_with(
        &fixture.spec(),
        &fixture.options(),
        &mut || true,
        &mut |_| group(SERVICE),
    )
    .unwrap_err();
    assert!(matches!(error, LaunchError::Cancelled));
    let mut checks = 0;
    let error = spawn_with(
        &fixture.spec(),
        &fixture.options(),
        &mut || {
            checks += 1;
            checks > 2
        },
        &mut |_| group(SERVICE),
    )
    .unwrap_err();
    assert!(matches!(error, LaunchError::Cancelled));
    std::thread::sleep(Duration::from_millis(220));
    assert_eq!(fixture.count(), 0);
}

#[test]
fn missing_or_failed_cgroup_observation_is_a_bounded_direct_fallback() {
    let fixture = Fixture::new("sleep 0.2");
    let launch = spawn_with(
        &fixture.spec(),
        &fixture.options(),
        &mut || false,
        &mut |_| Ok(None),
    )
    .unwrap();
    assert_eq!(
        finish(launch),
        LaunchRoute::Direct(DirectReason::CgroupUnavailable)
    );
    let launch = spawn_with(
        &fixture.spec(),
        &fixture.options(),
        &mut || false,
        &mut |pid| {
            if pid.is_none() {
                group(SERVICE)
            } else {
                Err(io::Error::other("authored unreadable child cgroup"))
            }
        },
    )
    .unwrap();
    assert_eq!(
        finish(launch),
        LaunchRoute::Direct(DirectReason::CgroupReadFailed)
    );
    assert_eq!(fixture.count(), 2);
}

#[test]
fn removed_variables_are_cleared_for_direct_and_scoped_launches() {
    // Cargo sets this for every test process, so the inherited value is real.
    assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some());
    let fixture = Fixture::new("");
    let spec = LaunchSpec::new(
        "/bin/sh",
        [
            OsString::from("-c"),
            OsString::from(
                "[ -z \"${CARGO_MANIFEST_DIR+x}\" ] || exit 42\nprintf 'run\\n' >> \"$1\"",
            ),
            OsString::from("fixture"),
            fixture.marker.clone().into_os_string(),
        ],
        fixture.root.clone(),
    )
    .unwrap()
    .with_removed_environment([OsString::from("CARGO_MANIFEST_DIR")])
    .unwrap();
    let direct = spawn_with(&spec, &ScopeOptions::default(), &mut || false, &mut |_| {
        group(SERVICE)
    })
    .unwrap();
    assert!(matches!(finish(direct), LaunchRoute::Direct(_)));
    let scoped = spawn_with(&spec, &fixture.options(), &mut || false, &mut |pid| {
        group(if pid.is_none() { SERVICE } else { SCOPE })
    })
    .unwrap();
    assert_eq!(finish(scoped), LaunchRoute::Scoped);
    assert_eq!(fixture.count(), 2);
}

#[test]
fn only_the_named_descriptors_survive_exec() {
    use std::os::fd::AsRawFd;
    let fixture = Fixture::new("");
    let kept = File::open("/dev/null").unwrap();
    let closed = File::open("/dev/null").unwrap();
    let spec = LaunchSpec::new(
        "/bin/sh",
        [
            OsString::from("-c"),
            OsString::from("[ -e \"/proc/$$/fd/$1\" ] && [ ! -e \"/proc/$$/fd/$2\" ] || exit 42\nprintf 'run\\n' >> \"$3\""),
            OsString::from("fixture"),
            OsString::from(kept.as_raw_fd().to_string()),
            OsString::from(closed.as_raw_fd().to_string()),
            fixture.marker.clone().into_os_string(),
        ],
        fixture.root.clone(),
    )
    .unwrap()
    .with_inherited_fds([kept.as_raw_fd()])
    .unwrap();
    let launch = spawn_with(&spec, &ScopeOptions::default(), &mut || false, &mut |_| {
        group(SERVICE)
    })
    .unwrap();
    assert!(matches!(finish(launch), LaunchRoute::Direct(_)));
    assert_eq!(fixture.count(), 1);
}

#[test]
fn bad_removed_names_and_standard_descriptors_are_rejected() {
    let spec = || LaunchSpec::new("/bin/true", [], "/tmp").unwrap();
    assert!(spec()
        .with_removed_environment([OsString::from("A=B")])
        .is_err());
    assert!(spec().with_removed_environment([OsString::new()]).is_err());
    assert!(spec().with_inherited_fds([2]).is_err());
    assert!(spec().with_inherited_fds([3]).is_ok());
}

#[test]
fn request_and_cgroup_input_limits_fail_before_launch() {
    assert!(LaunchSpec::new("relative", [], "/tmp").is_err());
    assert!(LaunchSpec::new(
        "/bin/true",
        [OsString::from("x".repeat(MAX_REQUEST_BYTES))],
        "/tmp"
    )
    .is_err());
    assert!(LaunchSpec::new("/bin/true", [], "/tmp")
        .unwrap()
        .with_environment([(OsString::from("BAD=KEY"), OsString::from("value"))])
        .is_err());
    let fixture = Fixture::new("");
    let path = fixture.root.join("cgroup");
    fs::write(&path, vec![b'x'; MAX_CGROUP_BYTES + 1]).unwrap();
    assert!(read_cgroup(&path).is_err());
    let mut options = fixture.options();
    options.handoff_timeout = Duration::ZERO;
    assert!(matches!(
        spawn_with(&fixture.spec(), &options, &mut || false, &mut |_| group(
            SERVICE
        )),
        Err(LaunchError::InvalidRequest(_))
    ));
    assert_eq!(fixture.count(), 0);
}

#[test]
fn reaped_runner_is_never_signalled_by_process_group() {
    let _guard = FIXTURES.lock().unwrap_or_else(|error| error.into_inner());
    let mut child = Command::new("/bin/sh")
        .args(["-c", "exit 0"])
        .spawn()
        .unwrap();
    // try_wait reaps the child and caches the status, exactly as the handoff
    // loop does before it breaks with RunnerExited.
    let deadline = Instant::now() + Duration::from_secs(2);
    while child.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "authored runner did not exit");
        std::thread::sleep(Duration::from_millis(2));
    }
    let mut signalled = Vec::new();
    stop_runner_with(child, Duration::from_secs(1), |pgid| {
        signalled.push(pgid);
        0
    })
    .unwrap();
    assert!(
        signalled.is_empty(),
        "signalled a reaped pgid: {signalled:?}"
    );
}

#[test]
fn live_runner_is_signalled_once_and_reaped() {
    let _guard = FIXTURES.lock().unwrap_or_else(|error| error.into_inner());
    let child = Command::new("/bin/sh")
        .args(["-c", "exec sleep 30"])
        .process_group(0)
        .spawn()
        .unwrap();
    let pid = child.id() as i32;
    let mut signalled = Vec::new();
    stop_runner_with(child, Duration::from_secs(2), |pgid| {
        signalled.push(pgid);
        kill_group(pgid)
    })
    .unwrap();
    assert_eq!(signalled, vec![pid]);
}

#[test]
fn donor_commit_is_recorded_in_peers_imported_code_table() {
    let source = include_str!("../linux_launch.rs");
    let peers = include_str!("../../../../PEERS.md");
    let donor = source
        .split("Adapted from RedTunic ")
        .nth(1)
        .and_then(|rest| rest.split(',').next())
        .expect("donor commit in the file header");
    assert_eq!(donor.len(), 40);
    let row = peers
        .lines()
        .find(|line| line.starts_with("| `linux_launch") && line.contains(donor))
        .expect("PEERS.md Imported code row for linux_launch at the donor commit");
    assert!(row.contains("GPL-3.0-or-later"));
}
