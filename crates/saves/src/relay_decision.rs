//! Pure decisions for save-relay revision states.
//!
//! Revisions are opaque caller-provided values. This module performs no I/O
//! and never performs the suggested transfer. A baseline is retained until a
//! caller observes both sides at the same revision; in particular, a transfer
//! suggestion is not an acknowledgment and must not advance durable state.
//!
//! Offline observations defer without changing the baseline. With no baseline,
//! matching sides are agreed, while one present side may suggest a first-sync
//! transfer. With a baseline, a single side changed from it may be copied to
//! the unchanged side; two distinct changes require explicit conflict
//! resolution. A missing side after agreement always requires explicit
//! resolution, never implicit deletion or overwrite.

/// The action a relay caller may consider after observing both sides.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RelayAction {
    /// Do not decide while the remote side cannot be observed.
    DeferOffline,
    /// There is no data on either side and no agreed history.
    NothingToSync,
    /// Both sides have the same revision.
    AlreadyAgreed,
    /// A first-sync transfer or a one-sided edit may be copied.
    SuggestTransfer { from: Side },
    /// The sides differ and the observations do not identify a safe direction.
    ResolveConflict,
    /// A side that was part of the agreed history is absent.
    ResolveMissingSide { missing: Side },
    /// Both sides from the agreed history are absent.
    ResolveBothMissing,
}

/// A side in the relay pair.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Local,
    Remote,
}

/// Result of evaluating one local/remote revision observation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RelayDecision<'a> {
    pub action: RelayAction,
    /// The last agreed revision. A newer revision is returned when both
    /// observed sides match. Transfer suggestions preserve the old baseline.
    pub baseline: Option<&'a str>,
}

/// Decide what to do with synthetic local and remote revisions.
pub fn decide<'a>(
    local: Option<&'a str>,
    remote: Option<&'a str>,
    baseline: Option<&'a str>,
    online: bool,
) -> RelayDecision<'a> {
    let retain = |action| RelayDecision { action, baseline };
    if !online {
        return retain(RelayAction::DeferOffline);
    }

    let action = match (local, remote, baseline) {
        (Some(local), Some(remote), _) if local == remote => {
            return RelayDecision {
                action: RelayAction::AlreadyAgreed,
                baseline: Some(local),
            };
        }
        (None, None, None) => RelayAction::NothingToSync,
        (None, None, Some(_)) => RelayAction::ResolveBothMissing,
        (None, Some(_), Some(_)) => RelayAction::ResolveMissingSide {
            missing: Side::Local,
        },
        (Some(_), None, Some(_)) => RelayAction::ResolveMissingSide {
            missing: Side::Remote,
        },
        (Some(_), None, None) => RelayAction::SuggestTransfer { from: Side::Local },
        (None, Some(_), None) => RelayAction::SuggestTransfer { from: Side::Remote },
        (Some(_), Some(remote), Some(base)) if remote == base => {
            RelayAction::SuggestTransfer { from: Side::Local }
        }
        (Some(local), Some(_), Some(base)) if local == base => {
            RelayAction::SuggestTransfer { from: Side::Remote }
        }
        (Some(_), Some(_), _) => RelayAction::ResolveConflict,
    };
    retain(action)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Case {
        name: &'static str,
        local: Option<&'static str>,
        remote: Option<&'static str>,
        baseline: Option<&'static str>,
        online: bool,
        action: RelayAction,
        result_baseline: Option<&'static str>,
    }

    #[test]
    fn decision_matrix() {
        use RelayAction as A;
        use Side as S;
        let cases = [
            Case {
                name: "empty first sync",
                local: None,
                remote: None,
                baseline: None,
                online: true,
                action: A::NothingToSync,
                result_baseline: None,
            },
            Case {
                name: "first local only",
                local: Some("l1"),
                remote: None,
                baseline: None,
                online: true,
                action: A::SuggestTransfer { from: S::Local },
                result_baseline: None,
            },
            Case {
                name: "first remote only",
                local: None,
                remote: Some("r1"),
                baseline: None,
                online: true,
                action: A::SuggestTransfer { from: S::Remote },
                result_baseline: None,
            },
            Case {
                name: "first pair agrees",
                local: Some("v1"),
                remote: Some("v1"),
                baseline: None,
                online: true,
                action: A::AlreadyAgreed,
                result_baseline: Some("v1"),
            },
            Case {
                name: "first pair differs",
                local: Some("l1"),
                remote: Some("r1"),
                baseline: None,
                online: true,
                action: A::ResolveConflict,
                result_baseline: None,
            },
            Case {
                name: "unchanged",
                local: Some("v1"),
                remote: Some("v1"),
                baseline: Some("v1"),
                online: true,
                action: A::AlreadyAgreed,
                result_baseline: Some("v1"),
            },
            Case {
                name: "local edit",
                local: Some("l2"),
                remote: Some("v1"),
                baseline: Some("v1"),
                online: true,
                action: A::SuggestTransfer { from: S::Local },
                result_baseline: Some("v1"),
            },
            Case {
                name: "remote edit",
                local: Some("v1"),
                remote: Some("r2"),
                baseline: Some("v1"),
                online: true,
                action: A::SuggestTransfer { from: S::Remote },
                result_baseline: Some("v1"),
            },
            Case {
                name: "divergent edits",
                local: Some("l2"),
                remote: Some("r2"),
                baseline: Some("v1"),
                online: true,
                action: A::ResolveConflict,
                result_baseline: Some("v1"),
            },
            Case {
                name: "local deleted",
                local: None,
                remote: Some("v1"),
                baseline: Some("v1"),
                online: true,
                action: A::ResolveMissingSide { missing: S::Local },
                result_baseline: Some("v1"),
            },
            Case {
                name: "remote deleted",
                local: Some("v1"),
                remote: None,
                baseline: Some("v1"),
                online: true,
                action: A::ResolveMissingSide { missing: S::Remote },
                result_baseline: Some("v1"),
            },
            Case {
                name: "both missing after agreement",
                local: None,
                remote: None,
                baseline: Some("v1"),
                online: true,
                action: A::ResolveBothMissing,
                result_baseline: Some("v1"),
            },
            Case {
                name: "converged revisions advance the baseline",
                local: Some("v2"),
                remote: Some("v2"),
                baseline: Some("v1"),
                online: true,
                action: A::AlreadyAgreed,
                result_baseline: Some("v2"),
            },
            Case {
                name: "offline defers even if stale observations agree",
                local: Some("v2"),
                remote: Some("v2"),
                baseline: Some("v1"),
                online: false,
                action: A::DeferOffline,
                result_baseline: Some("v1"),
            },
            Case {
                name: "offline without baseline",
                local: Some("v1"),
                remote: None,
                baseline: None,
                online: false,
                action: A::DeferOffline,
                result_baseline: None,
            },
        ];
        for case in cases {
            let got = decide(case.local, case.remote, case.baseline, case.online);
            assert_eq!(got.action, case.action, "{}", case.name);
            assert_eq!(got.baseline, case.result_baseline, "{}", case.name);
        }
    }
}
