//! Task supervision and failure classification (spec § 5.8).
//!
//! The single-process commitment means an unrecovered panic terminates the app.
//! This module owns the *policy* that classifies a `JoinHandle` failure:
//!
//! - **State-actor task panic ⇒ fatal.** Flush SQLite, exit non-zero so launchd
//!   restarts (`KeepAlive { Crashed, SuccessfulExit=false }`). No in-process
//!   resurrection — partially-owned platform handles cannot be rebuilt safely.
//! - **Pipeline task panic** (audio drain / OpenAI HTTP / Claude CLI / SQLite
//!   write) **⇒ degraded.** Transition the state machine to `Idle`, surface a
//!   `UiEvent::Error`, and mark the in-flight attempt `cancelled` (correction
//!   attempts get a cancelled `correction_attempts` row; the base session is
//!   never overwritten).
//!
//! The classification is a pure decision ([`classify_join_failure`] /
//! [`SupervisionPolicy::on_task_exit`]) so it is unit-testable without spawning
//! real panicking tasks; the L5 bootstrap owns the actual `tokio::select!` over
//! the live `JoinHandle`s and consults this policy.

/// The long-lived tasks the supervisor watches (spec § 5.8). The label is used
/// in the panic diagnostic so the degraded `UiEvent::Error` / attempt error
/// message identifies the component that died.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SupervisedTask {
    /// The state actor itself — its panic is fatal.
    StateActor,
    /// Audio drain task (ring → normalize).
    AudioDrain,
    /// OpenAI transcription HTTP task.
    Transcription,
    /// Claude CLI cleanup subprocess task.
    Cleanup,
    /// SQLite executor / write task.
    SqliteWrite,
}

impl SupervisedTask {
    /// Human label for diagnostics (`UiEvent::Error` / attempt error_message).
    pub fn label(self) -> &'static str {
        match self {
            SupervisedTask::StateActor => "state actor",
            SupervisedTask::AudioDrain => "audio drain",
            SupervisedTask::Transcription => "transcription",
            SupervisedTask::Cleanup => "cleanup",
            SupervisedTask::SqliteWrite => "sqlite write",
        }
    }

    /// Whether a panic in this task is fatal (only the state actor is, § 5.8).
    pub fn is_fatal_on_panic(self) -> bool {
        matches!(self, SupervisedTask::StateActor)
    }
}

/// How the supervisor must react to a task's exit (spec § 5.8).
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum SupervisionAction {
    /// Task ended normally (returned `Ok`); nothing to do.
    Ignore,
    /// Fatal: flush SQLite and exit the process non-zero (launchd restarts).
    FatalExit { component: &'static str },
    /// Degraded: return the state machine to `Idle`, surface an error, and mark
    /// the in-flight attempt `cancelled`. `message` is the user/diagnostic text.
    Degrade { message: String },
}

/// Classify a `JoinHandle` result for a supervised task (spec § 5.8).
///
/// `panicked` is `true` when the handle resolved to `Err(JoinError)` (a panic or
/// cancellation of the task). A clean `Ok` exit of a *pipeline* task is benign
/// ([`SupervisionAction::Ignore`]); a clean exit of the *state actor* would mean
/// the actor loop ended, which during normal operation only happens on
/// shutdown, so it is also `Ignore` here (the shutdown path drives exit itself).
pub fn classify_join_failure(task: SupervisedTask, panicked: bool) -> SupervisionAction {
    if !panicked {
        return SupervisionAction::Ignore;
    }
    if task.is_fatal_on_panic() {
        SupervisionAction::FatalExit {
            component: task.label(),
        }
    } else {
        SupervisionAction::Degrade {
            message: format!("{} task panicked; recording aborted", task.label()),
        }
    }
}

/// Stateless supervision policy holder (DI-friendly: the L5 bootstrap owns one
/// and calls [`on_task_exit`](Self::on_task_exit) from its `select!` loop).
#[derive(Clone, Copy, Debug, Default)]
pub struct SupervisionPolicy;

impl SupervisionPolicy {
    /// Decide the action for a supervised task that exited (panicked or not).
    pub fn on_task_exit(&self, task: SupervisedTask, panicked: bool) -> SupervisionAction {
        classify_join_failure(task, panicked)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_actor_panic_is_fatal() {
        assert!(SupervisedTask::StateActor.is_fatal_on_panic());
        assert_eq!(
            classify_join_failure(SupervisedTask::StateActor, true),
            SupervisionAction::FatalExit { component: "state actor" }
        );
    }

    #[test]
    fn pipeline_panics_are_degraded_not_fatal() {
        for task in [
            SupervisedTask::AudioDrain,
            SupervisedTask::Transcription,
            SupervisedTask::Cleanup,
            SupervisedTask::SqliteWrite,
        ] {
            assert!(!task.is_fatal_on_panic());
            match classify_join_failure(task, true) {
                SupervisionAction::Degrade { message } => {
                    assert!(message.contains(task.label()));
                    assert!(message.contains("panicked"));
                }
                other => panic!("expected Degrade for {task:?}, got {other:?}"),
            }
        }
    }

    #[test]
    fn clean_exit_is_ignored_for_every_task() {
        for task in [
            SupervisedTask::StateActor,
            SupervisedTask::AudioDrain,
            SupervisedTask::Transcription,
            SupervisedTask::Cleanup,
            SupervisedTask::SqliteWrite,
        ] {
            assert_eq!(classify_join_failure(task, false), SupervisionAction::Ignore);
        }
    }

    #[test]
    fn policy_delegates_to_classify() {
        let p = SupervisionPolicy;
        assert_eq!(
            p.on_task_exit(SupervisedTask::Transcription, false),
            SupervisionAction::Ignore
        );
        assert!(matches!(
            p.on_task_exit(SupervisedTask::Cleanup, true),
            SupervisionAction::Degrade { .. }
        ));
    }
}
