//! Pure Continue-session ordering for fake save and runtime services.
//!
//! The state machine deliberately knows nothing about a save backend or a
//! runtime. Adapters perform the effects and feed their completion events back
//! with the operation id they were given.

/// Monotonic identity used to correlate an effect with its completion.
/// IDs are scoped to one live session. Adapters route events to the session
/// that issued the effect.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct OperationId(u64);

impl OperationId {
    /// Returns the numeric identity for logging and adapter correlation.
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// Result of asking the save service to pull before launching.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PullResult {
    /// The local state is usable for this session.
    Usable,
    /// The service completed, but did not produce launchable state.
    Unusable,
}

/// Runtime exit outcome.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Exit {
    Clean,
    Crashed,
}

/// A typed failure retained by the terminal state until an explicit retry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SessionError {
    PullFailed,
    PullUnusable,
    LaunchFailed,
    Crashed,
    PushFailed,
    Busy,
    RetryRequired,
    RetryUnavailable,
    StaleCompletion,
    UnexpectedCompletion,
    OperationIdsExhausted,
}

/// Effects requested from the fake services.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Effect {
    Pull { operation: OperationId },
    Launch { operation: OperationId },
    Push { operation: OperationId },
}

/// Completion events supplied by fake services and the runtime.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Event {
    PullCompleted {
        operation: OperationId,
        result: PullResult,
    },
    PullFailed {
        operation: OperationId,
    },
    LaunchCompleted {
        operation: OperationId,
    },
    LaunchFailed {
        operation: OperationId,
    },
    Exited {
        operation: OperationId,
        outcome: Exit,
    },
    PushCompleted {
        operation: OperationId,
    },
    PushFailed {
        operation: OperationId,
    },
}

/// Externally observable Continue-session state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum State {
    Idle,
    Pulling { operation: OperationId },
    Launching { operation: OperationId },
    Running { operation: OperationId },
    Pushing { operation: OperationId },
    Failed { error: SessionError },
}

/// Pure ordering contract for Continue.
#[derive(Debug, Eq, PartialEq)]
pub struct ContinueSession {
    state: State,
    next_operation: u64,
}

impl ContinueSession {
    /// Creates an idle session starting at operation identity `1`.
    pub const fn new() -> Self {
        Self {
            state: State::Idle,
            next_operation: 1,
        }
    }

    /// Creates an idle session whose next allocated operation has identity
    /// `next`. Used by session runners executing an effect already issued by
    /// a [`ContinueSession`] so completion events carry matching identities.
    pub const fn idle_starting_at(next: OperationId) -> Self {
        Self {
            state: State::Idle,
            next_operation: next.0,
        }
    }

    /// Returns the current observable session state.
    pub const fn state(&self) -> State {
        self.state
    }

    /// Starts a new session by requesting a pull.
    pub fn start(&mut self) -> Result<Effect, SessionError> {
        match self.state {
            State::Idle => self.begin_pull(),
            State::Failed { .. } => Err(SessionError::RetryRequired),
            _ => Err(SessionError::Busy),
        }
    }

    /// Retries a terminal failure. A pending post-exit push retries directly.
    pub fn retry(&mut self) -> Result<Effect, SessionError> {
        match self.state {
            State::Failed {
                error: SessionError::PushFailed,
            } => self.begin_push(),
            State::Failed { .. } => self.begin_pull(),
            _ => Err(SessionError::RetryUnavailable),
        }
    }

    /// Applies one completion. Stale IDs never mutate state.
    pub fn apply(&mut self, event: Event) -> Result<Option<Effect>, SessionError> {
        match (self.state, event) {
            (
                State::Pulling { operation },
                Event::PullCompleted {
                    operation: event_operation,
                    result,
                },
            ) if operation == event_operation => match result {
                PullResult::Usable => {
                    let launch = self.next_id()?;
                    self.state = State::Launching { operation: launch };
                    Ok(Some(Effect::Launch { operation: launch }))
                }
                PullResult::Unusable => self.fail(SessionError::PullUnusable),
            },
            (
                State::Pulling { operation },
                Event::PullFailed {
                    operation: event_operation,
                },
            ) if operation == event_operation => self.fail(SessionError::PullFailed),
            (
                State::Launching { operation },
                Event::LaunchCompleted {
                    operation: event_operation,
                },
            ) if operation == event_operation => {
                self.state = State::Running { operation };
                Ok(None)
            }
            (
                State::Launching { operation },
                Event::LaunchFailed {
                    operation: event_operation,
                },
            ) if operation == event_operation => self.fail(SessionError::LaunchFailed),
            // Only clean exits trigger a post-exit push; crashes keep local state for recovery.
            (
                State::Running { operation },
                Event::Exited {
                    operation: event_operation,
                    outcome: Exit::Clean,
                },
            ) if operation == event_operation => self.begin_push().map(Some),
            (
                State::Running { operation },
                Event::Exited {
                    operation: event_operation,
                    outcome: Exit::Crashed,
                },
            ) if operation == event_operation => self.fail(SessionError::Crashed),
            (
                State::Pushing { operation },
                Event::PushCompleted {
                    operation: event_operation,
                },
            ) if operation == event_operation => {
                self.state = State::Idle;
                Ok(None)
            }
            (
                State::Pushing { operation },
                Event::PushFailed {
                    operation: event_operation,
                },
            ) if operation == event_operation => self.fail(SessionError::PushFailed),
            // Reject any completion whose ID does not match the active operation without mutating state.
            (_, event) if Some(event.operation()) != self.state.operation() => {
                Err(SessionError::StaleCompletion)
            }
            _ => Err(SessionError::UnexpectedCompletion),
        }
    }

    /// Allocates a new operation ID, transitions to `Pulling`, and returns a pull effect.
    fn begin_pull(&mut self) -> Result<Effect, SessionError> {
        let operation = self.next_id()?;
        self.state = State::Pulling { operation };
        Ok(Effect::Pull { operation })
    }

    /// Allocates a new operation ID, transitions to `Pushing`, and returns a push effect.
    fn begin_push(&mut self) -> Result<Effect, SessionError> {
        let operation = self.next_id()?;
        self.state = State::Pushing { operation };
        Ok(Effect::Push { operation })
    }

    /// Allocates the next monotonic `OperationId`, returning `OperationIdsExhausted` on overflow.
    fn next_id(&mut self) -> Result<OperationId, SessionError> {
        let id = OperationId(self.next_operation);
        self.next_operation = self
            .next_operation
            .checked_add(1)
            .ok_or(SessionError::OperationIdsExhausted)?;
        Ok(id)
    }

    /// Transitions to `State::Failed` with `error` and emits no further effect.
    fn fail(&mut self, error: SessionError) -> Result<Option<Effect>, SessionError> {
        self.state = State::Failed { error };
        Ok(None)
    }
}

impl Default for ContinueSession {
    // Starts in `State::Idle` with operation ID 1.
    fn default() -> Self {
        Self::new()
    }
}

impl Event {
    /// Extracts the correlating `OperationId` carried by any completion event.
    const fn operation(self) -> OperationId {
        match self {
            Self::PullCompleted { operation, .. }
            | Self::PullFailed { operation }
            | Self::LaunchCompleted { operation }
            | Self::LaunchFailed { operation }
            | Self::Exited { operation, .. }
            | Self::PushCompleted { operation }
            | Self::PushFailed { operation } => operation,
        }
    }
}

impl State {
    /// Returns the active `OperationId` when an operation is in flight, or `None` when idle/failed.
    const fn operation(self) -> Option<OperationId> {
        match self {
            Self::Pulling { operation }
            | Self::Launching { operation }
            | Self::Running { operation }
            | Self::Pushing { operation } => Some(operation),
            Self::Idle | Self::Failed { .. } => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pull_operation(effect: Effect) -> OperationId {
        match effect {
            Effect::Pull { operation } => operation,
            _ => panic!("expected pull"),
        }
    }

    #[test]
    fn usable_pull_launches_then_clean_exit_pushes() {
        let mut session = ContinueSession::new();
        let pull = pull_operation(session.start().unwrap());
        let launch = match session
            .apply(Event::PullCompleted {
                operation: pull,
                result: PullResult::Usable,
            })
            .unwrap()
        {
            Some(Effect::Launch { operation }) => operation,
            _ => panic!("expected launch"),
        };
        assert_eq!(
            session.apply(Event::LaunchCompleted { operation: launch }),
            Ok(None)
        );
        let push = match session
            .apply(Event::Exited {
                operation: launch,
                outcome: Exit::Clean,
            })
            .unwrap()
        {
            Some(Effect::Push { operation }) => operation,
            _ => panic!("expected push"),
        };
        assert_eq!(session.state(), State::Pushing { operation: push });
        assert_eq!(
            session.apply(Event::PushCompleted { operation: push }),
            Ok(None)
        );
        assert_eq!(session.state(), State::Idle);
    }

    #[test]
    fn stale_pull_completion_is_rejected_without_launch() {
        let mut session = ContinueSession::new();
        let pull = pull_operation(session.start().unwrap());
        assert_eq!(
            session.apply(Event::PullCompleted {
                operation: OperationId(pull.get() + 1),
                result: PullResult::Usable,
            }),
            Err(SessionError::StaleCompletion)
        );
        assert_eq!(session.state(), State::Pulling { operation: pull });
    }

    #[test]
    fn unusable_pull_and_pull_failure_require_explicit_retry() {
        let mut session = ContinueSession::new();
        let pull = pull_operation(session.start().unwrap());
        assert_eq!(
            session.apply(Event::PullCompleted {
                operation: pull,
                result: PullResult::Unusable,
            }),
            Ok(None)
        );
        assert_eq!(
            session.state(),
            State::Failed {
                error: SessionError::PullUnusable
            }
        );
        assert_eq!(session.start(), Err(SessionError::RetryRequired));
        let retry_pull = pull_operation(session.retry().unwrap());
        assert_ne!(retry_pull, pull);

        assert_eq!(
            session.apply(Event::PullFailed {
                operation: retry_pull
            }),
            Ok(None)
        );
        assert_eq!(
            session.state(),
            State::Failed {
                error: SessionError::PullFailed
            }
        );
    }

    #[test]
    fn failed_push_retries_without_pulling_or_launching_again() {
        use crate::launcher_focus::{Action, Effect as FocusEffect, LauncherFocus};

        let mut focus = LauncherFocus::new(crate::Settings::default());
        assert_eq!(focus.handle(Action::Confirm), Some(FocusEffect::Continue));
        let mut session = ContinueSession::new();
        let pull = pull_operation(session.start().unwrap());
        assert_eq!(session.start(), Err(SessionError::Busy));
        assert_eq!(session.retry(), Err(SessionError::RetryUnavailable));
        assert_eq!(
            session.apply(Event::LaunchCompleted { operation: pull }),
            Err(SessionError::UnexpectedCompletion)
        );
        let Some(Effect::Launch { operation: launch }) = session
            .apply(Event::PullCompleted {
                operation: pull,
                result: PullResult::Usable,
            })
            .unwrap()
        else {
            panic!("expected launch");
        };
        session
            .apply(Event::LaunchCompleted { operation: launch })
            .unwrap();
        assert_eq!(
            session.apply(Event::LaunchCompleted { operation: launch }),
            Err(SessionError::UnexpectedCompletion)
        );
        let Some(Effect::Push { operation: push }) = session
            .apply(Event::Exited {
                operation: launch,
                outcome: Exit::Clean,
            })
            .unwrap()
        else {
            panic!("expected push");
        };
        session
            .apply(Event::PushFailed { operation: push })
            .unwrap();
        assert_eq!(
            session.state(),
            State::Failed {
                error: SessionError::PushFailed
            }
        );
        assert_eq!(session.start(), Err(SessionError::RetryRequired));
        let Effect::Push { operation: retry } = session.retry().unwrap() else {
            panic!("expected push retry");
        };
        assert_ne!(push, retry);
        assert_eq!(
            session.apply(Event::PushCompleted { operation: push }),
            Err(SessionError::StaleCompletion)
        );
        assert_eq!(session.state(), State::Pushing { operation: retry });
        session
            .apply(Event::PushCompleted { operation: retry })
            .unwrap();
        assert_eq!(session.state(), State::Idle);
    }

    #[test]
    fn launch_failure_never_pushes_and_retry_starts_with_pull() {
        let mut session = ContinueSession::new();
        let pull = pull_operation(session.start().unwrap());
        let Some(Effect::Launch { operation }) = session
            .apply(Event::PullCompleted {
                operation: pull,
                result: PullResult::Usable,
            })
            .unwrap()
        else {
            panic!("expected launch");
        };
        assert_eq!(session.apply(Event::LaunchFailed { operation }), Ok(None));
        assert_eq!(
            session.state(),
            State::Failed {
                error: SessionError::LaunchFailed
            }
        );
        let fresh = pull_operation(session.retry().unwrap());
        assert_eq!(
            session.apply(Event::Exited {
                operation,
                outcome: Exit::Clean
            }),
            Err(SessionError::StaleCompletion)
        );
        assert_eq!(session.state(), State::Pulling { operation: fresh });
    }

    #[test]
    fn crash_is_terminal_and_never_requests_push() {
        let mut session = ContinueSession::new();
        let pull = pull_operation(session.start().unwrap());
        let launch = match session
            .apply(Event::PullCompleted {
                operation: pull,
                result: PullResult::Usable,
            })
            .unwrap()
        {
            Some(Effect::Launch { operation }) => operation,
            _ => panic!("expected launch"),
        };
        session
            .apply(Event::LaunchCompleted { operation: launch })
            .unwrap();
        assert_eq!(
            session.apply(Event::Exited {
                operation: launch,
                outcome: Exit::Crashed
            }),
            Ok(None)
        );
        assert_eq!(
            session.state(),
            State::Failed {
                error: SessionError::Crashed
            }
        );
    }
}
