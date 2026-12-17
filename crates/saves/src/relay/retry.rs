//! Deterministic exponential backoff policy for transient save-relay failures.
//!
//! Only transient offline, deferred, timeout, or upstream server errors are eligible
//! for retry; authentication (`NotSetUp` / `Unauthorized`), conflict, held, and malformed
//! responses fail immediately so the session never loops on user-actionable states.

use super::cli::RelayCliError;
use super::envelope::{EnvelopeError, FailureClass};
use super::mobile::MobileRelayError;
use std::time::Duration;

/// Deterministic exponential backoff policy for transient relay failures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetryBackoffPolicy {
    /// Total attempts allowed (initial attempt + retries). `0` or `1` disables retries.
    pub max_attempts: u32,
    /// Delay before the first retry, in milliseconds.
    pub initial_delay_ms: u64,
    /// Upper bound on any computed retry delay, in milliseconds.
    pub max_delay_ms: u64,
    /// Multiplicative growth factor applied per subsequent retry (clamped to `>= 1`).
    pub multiplier: u32,
}

impl Default for RetryBackoffPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 3,
            initial_delay_ms: 500,
            max_delay_ms: 8_000,
            multiplier: 2,
        }
    }
}

/// Outcome of consulting [`RetryBackoffPolicy`] after a failed attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetryDecision {
    /// Wait for the returned duration before trying again.
    RetryAfter(Duration),
    /// Do not retry again; surface the failure to the caller.
    GiveUp,
}

impl RetryBackoffPolicy {
    /// Constructs a new [`RetryBackoffPolicy`].
    pub const fn new(
        max_attempts: u32,
        initial_delay_ms: u64,
        max_delay_ms: u64,
        multiplier: u32,
    ) -> Self {
        Self {
            max_attempts,
            initial_delay_ms,
            max_delay_ms,
            multiplier,
        }
    }

    /// Computes the retry decision after `failed_attempt` (1-indexed: `1` after the first
    /// failure, `2` after the second, and so on).
    ///
    /// Returns [`RetryDecision::GiveUp`] when `failed_attempt == 0` or
    /// `failed_attempt >= self.max_attempts`.
    pub fn next_decision(&self, failed_attempt: u32) -> RetryDecision {
        if failed_attempt == 0 || failed_attempt >= self.max_attempts {
            return RetryDecision::GiveUp;
        }
        let mult = u64::from(self.multiplier.max(1));
        let mut delay_ms = self.initial_delay_ms.min(self.max_delay_ms);
        for _ in 1..failed_attempt {
            delay_ms = delay_ms.saturating_mul(mult).min(self.max_delay_ms);
        }
        RetryDecision::RetryAfter(Duration::from_millis(delay_ms))
    }

    /// Combines error retryability with [`Self::next_decision`].
    pub fn decide_for_error(&self, failed_attempt: u32, retryable: bool) -> RetryDecision {
        if !retryable {
            return RetryDecision::GiveUp;
        }
        self.next_decision(failed_attempt)
    }
}

/// Returns `true` when a [`RelayCliError`] represents a transient offline, timeout, deferred,
/// or upstream server failure that may succeed on retry.
pub fn is_retryable_relay_error(err: &RelayCliError) -> bool {
    match err {
        RelayCliError::Offline | RelayCliError::Deferred | RelayCliError::Timeout => true,
        RelayCliError::Envelope(EnvelopeError::Failed {
            class: FailureClass::Server,
            ..
        }) => true,
        RelayCliError::InvalidPath(_)
        | RelayCliError::WrongSaveDir
        | RelayCliError::Spawn(_)
        | RelayCliError::Process(_)
        | RelayCliError::NoExitCode
        | RelayCliError::OutputTooLarge
        | RelayCliError::NotSetUp { .. }
        | RelayCliError::Conflict
        | RelayCliError::Held { .. }
        | RelayCliError::MissingRevision
        | RelayCliError::Envelope(_) => false,
    }
}

/// Returns `true` when a [`MobileRelayError`] represents a transient offline, timeout, deferred,
/// or 5xx/429/408 HTTP failure that may succeed on retry.
pub fn is_retryable_mobile_error(err: &MobileRelayError) -> bool {
    match err {
        MobileRelayError::Offline | MobileRelayError::Deferred | MobileRelayError::Timeout => true,
        MobileRelayError::HttpStatus(code) => {
            *code == 408 || *code == 429 || (500..=599).contains(code)
        }
        MobileRelayError::Envelope(EnvelopeError::Failed {
            class: FailureClass::Server,
            ..
        }) => true,
        MobileRelayError::InvalidEndpoint(_)
        | MobileRelayError::InvalidGameId
        | MobileRelayError::InvalidSaveDir
        | MobileRelayError::WrongSaveDir
        | MobileRelayError::Unauthorized
        | MobileRelayError::Conflict
        | MobileRelayError::Held { .. }
        | MobileRelayError::ResponseTooLarge { .. }
        | MobileRelayError::Transport(_)
        | MobileRelayError::MissingRevision
        | MobileRelayError::Envelope(_) => false,
    }
}
