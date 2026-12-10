# Linux peer import: acknowledged launcher scope handoff

Issue [#204](https://github.com/iannitram/OOT-Universal/issues/204), reviewed
against starting main d43a6213f81ed91e525d826b980a1612647d3344.

## Missing capability and selected source

Current main has typed launch flags, desktop Exec quoting, Steam VDF/artwork
helpers and synthetic build process containment. It has no application launch
adapter for a desktop launcher's systemd service lifetime. A new process
session alone does not move a child out of that control group: closing the
launcher can terminate its launched application.

The selected donor is RedTunic
46978c757c500b62a690ab05d2485915472bc27a. Its live main was independently
confirmed on December 10. The isolated source is
[builder/linux/hookshot_builder.py, lines 193–265](https://github.com/spacefarergames/RedTunic/blob/46978c757c500b62a690ab05d2485915472bc27a/builder/linux/hookshot_builder.py#L193-L265):
read_cgroup, own_scope, wait_scope and start_scoped.
The donor's
[authored scope tests](https://github.com/spacefarergames/RedTunic/blob/46978c757c500b62a690ab05d2485915472bc27a/tests/test_linux_play_scope.py)
describe the delayed/failing-runner duplicate-launch risk and use a permission
socket before target execution.

Other search results: HeyListen main
794a704c90057d7c45ac8bf415c4a5c24a328d9b carries the same lineage's Linux
builder; maintained Longshot's remote HEAD was
4c591fbe8d2e947e589cbe8ddb99f81546cce595, but its tree API returned 403
during this search. No source or behavior is attributed to that inaccessible
tree. The prior quoting/Steam audit and current open critical-path PRs were
checked before choosing this separate launcher boundary.

## Adaptation

The new Linux-only platform-support::linux_launch module provides:

- A bounded LaunchSpec with an absolute trusted executable/cwd, literal
  argv and optional environment overrides. It inherits the current environment;
  it is a process-launch helper, not a security sandbox or executable verifier.
- spawn_cancellable and explicit ScopeOptions. The caller supplies a
  trusted absolute systemd-run path; no PATH search or global setting change
  occurs. No runner, unavailable unified cgroup, or an existing scope takes
  the direct path.
- For a launcher service, a private-process-group runner that starts a fixed
  shell gate through systemd-run --user --scope --collect --quiet --.
  The target receives permission only after the real runner's unified
  cgroup is outside the launcher's service subtree.
- An EOF-safe permission protocol. Failed, late, timed-out or cancelled
  attempts close the gate before stopping/reaping the owned runner. Direct
  fallback happens only afterward and at most once. Cleanup failure suppresses
  fallback and returns the runner handle to the caller.

Unlike the donor, the adapter does not first run a separate true probe:
it checks the actual gated handoff and safely falls back if that attempt fails.
The gate uses stdin, leaving application stdin restored to null before exec.
No caller argument is interpolated into the fixed shell program.

Cgroup inputs are bounded at 64 KiB; request count and combined argument,
path and environment bytes are bounded. Handoff and cleanup deadlines have
explicit maximums. The caller owns the returned process's later lifetime,
shutdown and wait; cancellation here covers the pre-permission handoff.
The failed runner receives a process-group kill and its direct process is
reaped within the cleanup deadline. This does not promise containment of
arbitrary hostile programs that deliberately escape their process group.

This is a reusable process adapter. No production launcher, save-session
wiring, real systemd handoff, Steam profile modification, game execution or
owner-device acceptance is established by the authored tests.

## License and retained credit

The donor's
[NOTICE.md](https://github.com/spacefarergames/RedTunic/blob/46978c757c500b62a690ab05d2485915472bc27a/NOTICE.md)
declares GPL-3.0-or-later and credits ProjectReLink, Longshot and Hookshot.
Its
[LICENSE](https://github.com/spacefarergames/RedTunic/blob/46978c757c500b62a690ab05d2485915472bc27a/LICENSE)
is the GPL version 3 text. Both are retained, unmodified, as
crates/platform-support/licenses/redtunic-NOTICE.md and
redtunic-GPL-3.0.txt. The adapted module records the exact source and credits
the RedTunic, Longshot and Hookshot contributors. No coupled builder UI,
game-specific paths, diagnostics script or game material was imported.
The selected ProjectReLink base pin is unchanged.

## Linux validation

Host: Linux x86-64, Rust/Cargo 1.100.0. No Windows/Apple job was manually
started or retried; normal automatic PR workflows remain separate.

    CARGO_BUILD_JOBS=2 cargo test --locked -p oot-platform-support
    CARGO_BUILD_JOBS=2 cargo build --locked -p oot-platform-support --all-targets
    cargo fmt --all --check
    CARGO_BUILD_JOBS=2 cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
    git diff --check

All passed: 43 platform-support tests, including 13 new launcher tests, zero
failures or ignored tests. These exercise direct and scoped argv/environment
preservation, successful/delayed acknowledgment, absent/exited runner,
deadline fallback, closed/truncated/invalid permission, broken gate write,
cancellation including after escape, retained ownership on cleanup failure,
and cgroup/request bounds.

An initial expanded test run passed 12 of 13 cases: the closed-input fixture
took the runner-start-failed route rather than the intended broken-gate route.
The isolated case passed; fixture creation and subprocess lifetimes were then
serialized to avoid cross-test fork/write-descriptor races. The complete
platform suite passed afterward. The failed run was recorded on #204.

All process fixtures are disposable authored shell programs with injected
cgroup observations. They invoke neither the real systemd runner nor a game,
and write only their own temporary test markers. Independent review and final
exact-head re-review remain required before integration.
