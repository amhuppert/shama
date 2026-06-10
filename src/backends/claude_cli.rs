//! `ClaudeCliCleanup` — the v1 [`CleanupBackend`] (spec § 6 "Claude CLI
//! invocation contract", "Cleanup invocation transport"; FR-G5.3/5.5).
//!
//! Shells out to the resolved `claude` binary with the PARITY argv from L1
//! ([`prompts::build_claude_argv`]) and maps the result:
//!
//! - exit code `0` **and** non-empty trimmed stdout → [`CleanupOutcome::Ok`];
//! - any failure (missing binary, non-zero exit, empty stdout, timeout) →
//!   [`CleanupOutcome::Fallback`] carrying the raw transcript for **normal**
//!   cleanup, or [`CleanupOutcome::Failed`] for a **correction**. The flow is
//!   distinguished at this seam solely by whether
//!   `CleanupInput::refinement_instructions` is `Some` (spec § 6 `CleanupInput`):
//!   the actor still owns the durable *row* shape, but the backend already emits
//!   the matching `Fallback`/`Failed` variant the actor expects (spec § 6
//!   `ClaudeCliCleanup`). A user-initiated cancel surfaces as `Err(Cancelled)`
//!   so the actor can distinguish "cancelled" from "failed".
//!
//! ## Process-group + cancellation (HARD requirement, spec § 6)
//!
//! The child is spawned as its own process-group leader via `setsid()` in a
//! `pre_exec` hook so cancellation/timeout can `kill(-pid, SIGTERM)` the **whole
//! group** (forked subagents/MCP children included) and, after
//! `cleanup.sigkill_after_ms` (default 2 s), `SIGKILL` the same group.
//! `kill_on_drop(true)` is a backstop. This lives in the Unix
//! [`TokioProcessSpawn`]; the policy (transport, outcome, timeout) lives in
//! [`ClaudeCliCleanup::clean`] and is unit-tested against a [`fakes`] spawn.
//!
//! ## Transport selection (spec § 6 "Cleanup invocation transport", FR-G5.12)
//!
//! When `len(prompt) + len(system_prompt) ≤ 256 KiB` the prompt rides in argv;
//! above that, v1's recorded large-prompt transport is **stdin** (the
//! development default the spec permits until the Phase-0 mini-spec is locked).
//! The chosen [`Transport`] is returned to the caller (the actor persists it in
//! `app_meta.cleanup_prompt_transport`).

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;

use crate::backends::{CleanupBackend, CleanupInput, CleanupOutcome};
use crate::error::{AppError, Result};
use crate::prompts::correction::{
    build_correction_prompt, CorrectionPromptInputs, CORRECTION_SYSTEM_PROMPT,
};
use crate::prompts::file_mode::{
    build_file_mode_cleanup_prompt, FileModeCleanupPromptInputs, FILE_MODE_CLEANUP_SYSTEM_PROMPT,
};
use crate::prompts::{build_claude_argv, build_cleanup_prompt, CleanupPromptInputs, CLEANUP_SYSTEM_PROMPT};

/// The argv-transport size threshold: `len(prompt)+len(system_prompt)` in UTF-8
/// bytes (spec § 6 "argv path", FR-G5.12 cleanup soft cap).
pub const ARGV_TRANSPORT_MAX_BYTES: usize = 256 * 1024;

/// Default cleanup timeout (spec § 6: `cleanup.timeout_ms`, default 180 s).
pub const DEFAULT_CLEANUP_TIMEOUT: Duration = Duration::from_secs(180);
/// Default SIGTERM→SIGKILL escalation delay (spec § 6: `cleanup.sigkill_after_ms`).
pub const DEFAULT_SIGKILL_AFTER: Duration = Duration::from_secs(2);

/// Large-prompt transport recorded in `app_meta.cleanup_prompt_transport`
/// (spec § 6). v1 uses `Argv` under the threshold and `Stdin` above it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Transport {
    /// Prompt passed as the `-p` argv value (default, small prompts).
    Argv,
    /// Prompt piped to the child's stdin (v1 large-prompt transport).
    Stdin,
}

impl Transport {
    /// Stable string used for `app_meta.cleanup_prompt_transport`.
    pub fn as_str(self) -> &'static str {
        match self {
            Transport::Argv => "argv",
            Transport::Stdin => "stdin",
        }
    }
}

/// Tunable cleanup policy (spec § 6; `cleanup.*` in `settings.toml`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CleanupPolicy {
    pub timeout: Duration,
    pub sigkill_after: Duration,
    pub argv_max_bytes: usize,
}

impl Default for CleanupPolicy {
    fn default() -> Self {
        CleanupPolicy {
            timeout: DEFAULT_CLEANUP_TIMEOUT,
            sigkill_after: DEFAULT_SIGKILL_AFTER,
            argv_max_bytes: ARGV_TRANSPORT_MAX_BYTES,
        }
    }
}

/// A request to run the resolved `claude` binary once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpawnRequest {
    /// Resolved program path (e.g. `/usr/local/bin/claude`).
    pub program: String,
    /// Full argv **after** the program name (from L1 [`build_claude_argv`]).
    pub args: Vec<String>,
    /// When `Some`, the bytes to write to the child's stdin (stdin transport);
    /// when `None`, stdin is `/dev/null` (argv transport).
    pub stdin_data: Option<Vec<u8>>,
    /// Wall-clock timeout before the SIGTERM→SIGKILL escalation begins.
    pub timeout: Duration,
    /// Delay between SIGTERM and SIGKILL to the process group.
    pub sigkill_after: Duration,
}

/// The captured result of one subprocess run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessOutput {
    /// `Some(code)` on normal exit; `None` if killed by signal / timeout.
    pub exit_code: Option<i32>,
    /// Captured stdout (not yet trimmed).
    pub stdout: String,
    /// Captured stderr (logged by char-count; redacted, spec § 6).
    pub stderr: String,
    /// True when the run hit its timeout and was force-terminated.
    pub timed_out: bool,
}

impl ProcessOutput {
    /// Whether this run is a cleanup *success* per the § 6 contract: exit 0 with
    /// non-empty trimmed stdout.
    fn is_success(&self) -> bool {
        self.exit_code == Some(0) && !self.stdout.trim().is_empty()
    }
}

/// The subprocess seam. The single implementor that touches `tokio::process`
/// (the Unix [`TokioProcessSpawn`]) also owns the setsid / process-group
/// SIGTERM→SIGKILL / `kill_on_drop` behavior; tests inject a [`fakes`] spawn.
#[async_trait]
pub trait ProcessSpawn: Send + Sync {
    /// Run the request to completion (or until cancel/timeout), returning the
    /// captured output. A cooperative `cancel` triggers the same group-kill
    /// escalation as a timeout. Spawn failures (e.g. missing binary) surface as
    /// [`AppError::Cleanup`] so the backend can map them to a fallback.
    async fn run(&self, req: &SpawnRequest, cancel: &CancellationToken) -> Result<ProcessOutput>;
}

/// The Claude-CLI cleanup backend.
pub struct ClaudeCliCleanup {
    claude_path: String,
    policy: CleanupPolicy,
    spawn: Arc<dyn ProcessSpawn>,
}

impl std::fmt::Debug for ClaudeCliCleanup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClaudeCliCleanup")
            .field("claude_path", &self.claude_path)
            .field("policy", &self.policy)
            .finish_non_exhaustive()
    }
}

/// The assembled prompt pair plus the model, ready to transport.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssembledCleanup {
    pub system_prompt: String,
    pub user_prompt: String,
    pub model: Option<String>,
    /// True when this is a refinement (correction) cleanup.
    pub is_correction: bool,
}

impl ClaudeCliCleanup {
    /// Construct the production backend with the real Unix subprocess spawn.
    pub fn new(claude_path: String, policy: CleanupPolicy) -> Self {
        Self::with_spawn(claude_path, policy, default_spawn())
    }

    /// Construct from an injected spawn (tests substitute a fake).
    pub fn with_spawn(claude_path: String, policy: CleanupPolicy, spawn: Arc<dyn ProcessSpawn>) -> Self {
        ClaudeCliCleanup {
            claude_path,
            policy,
            spawn,
        }
    }

    /// Assemble the system + user prompt and model from a [`CleanupInput`],
    /// selecting one of three templates (spec § 6 `CleanupInput`):
    ///
    /// 1. **correction** when `refinement_instructions` is present (FR-G7);
    /// 2. **file mode** when a non-empty `prior_output` is present and this is
    ///    not a correction — the `serve` `context` parity path (FR-G10.3);
    /// 3. **normal** otherwise.
    ///
    /// Pure and PARITY-bound via L1; testable without a subprocess.
    pub fn assemble(input: &CleanupInput<'_>) -> AssembledCleanup {
        let snap = input.config_snapshot;
        let model = snap.claude_model.clone();
        if let Some(instr) = input.refinement_instructions {
            let user = build_correction_prompt(&CorrectionPromptInputs {
                context_files: &snap.context_files,
                vocabulary_files: &snap.vocabulary_files,
                instructions_files: &snap.instructions_files,
                raw_transcript: input.raw_transcript,
                prior_clean: input.prior_clean.unwrap_or(""),
                refinement_instructions: instr,
            });
            AssembledCleanup {
                system_prompt: CORRECTION_SYSTEM_PROMPT.to_string(),
                user_prompt: user,
                model,
                is_correction: true,
            }
        } else if let Some(prior) = input.prior_output.filter(|p| !p.is_empty()) {
            // File mode (TS `isFileMode = !!priorOutput`): the serve `context`
            // form field continues a prior document (FR-G10.3 parity).
            let user = build_file_mode_cleanup_prompt(&FileModeCleanupPromptInputs {
                context_files: &snap.context_files,
                vocabulary_files: &snap.vocabulary_files,
                instructions_files: &snap.instructions_files,
                transcription: input.raw_transcript,
                prior_output: prior,
            });
            AssembledCleanup {
                system_prompt: FILE_MODE_CLEANUP_SYSTEM_PROMPT.to_string(),
                user_prompt: user,
                model,
                is_correction: false,
            }
        } else {
            let user = build_cleanup_prompt(&CleanupPromptInputs {
                context_files: &snap.context_files,
                vocabulary_files: &snap.vocabulary_files,
                instructions_files: &snap.instructions_files,
                transcription: input.raw_transcript,
            });
            AssembledCleanup {
                system_prompt: CLEANUP_SYSTEM_PROMPT.to_string(),
                user_prompt: user,
                model,
                is_correction: false,
            }
        }
    }

    /// Decide the transport for an assembled prompt pair (spec § 6, FR-G5.12):
    /// `Argv` while `len(user)+len(system) ≤ argv_max_bytes`, else `Stdin`.
    pub fn decide_transport(&self, a: &AssembledCleanup) -> Transport {
        let combined = a.user_prompt.len() + a.system_prompt.len();
        if combined <= self.policy.argv_max_bytes {
            Transport::Argv
        } else {
            Transport::Stdin
        }
    }

    /// Build the [`SpawnRequest`] for an assembled prompt + transport. For
    /// `Stdin` transport the `-p` value is emptied and the prompt body is piped
    /// to stdin instead (the v1 development large-prompt transport, spec § 6).
    fn build_spawn(&self, a: &AssembledCleanup, transport: Transport) -> SpawnRequest {
        let (argv_prompt, stdin_data) = match transport {
            Transport::Argv => (a.user_prompt.as_str(), None),
            Transport::Stdin => ("", Some(a.user_prompt.clone().into_bytes())),
        };
        let args = build_claude_argv(argv_prompt, &a.system_prompt, a.model.as_deref());
        SpawnRequest {
            program: self.claude_path.clone(),
            args,
            stdin_data,
            timeout: self.policy.timeout,
            sigkill_after: self.policy.sigkill_after,
        }
    }

    /// Map a subprocess outcome to the durable [`CleanupOutcome`] given whether
    /// this was a correction (spec § 6): success → `Ok`; any failure →
    /// `Failed` for corrections, `Fallback { text: raw }` for normal cleanup.
    fn map_outcome(
        output: Result<ProcessOutput>,
        raw_transcript: &str,
        is_correction: bool,
    ) -> CleanupOutcome {
        let fail = |error: String| {
            if is_correction {
                CleanupOutcome::Failed { error }
            } else {
                CleanupOutcome::Fallback {
                    text: raw_transcript.to_string(),
                    error,
                }
            }
        };
        match output {
            Ok(out) if out.is_success() => CleanupOutcome::Ok {
                text: out.stdout.trim().to_string(),
            },
            Ok(out) if out.timed_out => fail(format!(
                "claude cleanup timed out (exit {:?})",
                out.exit_code
            )),
            Ok(out) => {
                // exit 0 + empty stdout, or non-zero exit.
                let reason = if out.exit_code == Some(0) {
                    "claude produced empty output".to_string()
                } else {
                    format!(
                        "claude exited with {:?}: {} stderr chars",
                        out.exit_code,
                        out.stderr.chars().count()
                    )
                };
                fail(reason)
            }
            Err(e) => fail(format!("claude spawn failed: {e}")),
        }
    }
}

#[async_trait]
impl CleanupBackend for ClaudeCliCleanup {
    async fn clean(&self, input: CleanupInput<'_>, cancel: CancellationToken) -> Result<CleanupOutcome> {
        let assembled = Self::assemble(&input);
        let transport = self.decide_transport(&assembled);
        tracing::debug!(
            transport = transport.as_str(),
            is_correction = assembled.is_correction,
            sys_chars = assembled.system_prompt.len(),
            prompt_chars = assembled.user_prompt.len(),
            "claude cleanup transport selected"
        );
        if cancel.is_cancelled() {
            // Pre-cancelled: surface a cancel for the actor (it records the
            // cancelled attempt/session row). We return Err(Cancelled) rather
            // than a fallback so cancel is distinguishable from failure.
            return Err(AppError::Cancelled);
        }
        let req = self.build_spawn(&assembled, transport);
        let output = self.spawn.run(&req, &cancel).await;
        // A cooperative cancel surfaced by the spawn becomes Err(Cancelled).
        if let Err(AppError::Cancelled) = &output {
            return Err(AppError::Cancelled);
        }
        Ok(Self::map_outcome(
            output,
            input.raw_transcript,
            assembled.is_correction,
        ))
    }
}

// ---------------------------------------------------------------------------
// Production spawn (Unix): the only code touching tokio::process + libc.
// ---------------------------------------------------------------------------

/// The production [`ProcessSpawn`] for the current platform.
fn default_spawn() -> Arc<dyn ProcessSpawn> {
    #[cfg(unix)]
    {
        Arc::new(unix_spawn::TokioProcessSpawn)
    }
    #[cfg(not(unix))]
    {
        Arc::new(unsupported::UnsupportedSpawn)
    }
}

#[cfg(unix)]
mod unix_spawn {
    use super::*;
    use std::process::Stdio;
    use tokio::io::AsyncWriteExt;
    use tokio::process::Command;

    /// Real Unix subprocess spawn with setsid + process-group SIGTERM→SIGKILL.
    #[derive(Debug)]
    pub struct TokioProcessSpawn;

    #[async_trait]
    impl ProcessSpawn for TokioProcessSpawn {
        async fn run(
            &self,
            req: &SpawnRequest,
            cancel: &CancellationToken,
        ) -> Result<ProcessOutput> {
            let mut cmd = Command::new(&req.program);
            cmd.args(&req.args)
                .stdin(if req.stdin_data.is_some() {
                    Stdio::piped()
                } else {
                    Stdio::null()
                })
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);

            // HARD requirement (spec § 6): become our own process-group leader
            // so kill(-pid, …) reaches forked subagents/MCP children.
            // SAFETY: setsid() is async-signal-safe and the only call we make in
            // the child between fork and exec.
            unsafe {
                cmd.pre_exec(|| {
                    if libc::setsid() == -1 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }

            let mut child = cmd
                .spawn()
                .map_err(|e| AppError::Cleanup(format!("spawn {}: {e}", req.program)))?;

            // Child pid == process-group id (it is the session/group leader).
            let pid = child.id().map(|p| p as i32);

            // Drain stdout/stderr CONCURRENTLY with the wait. Reading only after
            // the child exits would deadlock if the child fills a pipe buffer
            // (~64 KiB) while we block on wait — `claude` output can exceed that.
            // The reader tasks own the pipe handles and run to EOF on exit/kill.
            let stdout_task = spawn_pipe_reader(child.stdout.take());
            let stderr_task = spawn_pipe_reader(child.stderr.take());

            // Stream the stdin transport body concurrently too, then close it.
            let stdin_task = req.stdin_data.clone().and_then(|data| {
                child.stdin.take().map(|mut stdin| {
                    tokio::spawn(async move {
                        let _ = stdin.write_all(&data).await;
                        let _ = stdin.shutdown().await;
                    })
                })
            });

            // Drive the child to completion, racing cancel and the timeout. On
            // either, escalate SIGTERM→(sigkill_after)→SIGKILL to the GROUP.
            let timed_out;
            tokio::select! {
                _ = child.wait() => {
                    timed_out = false;
                }
                _ = cancel.cancelled() => {
                    Self::terminate_group(pid, req.sigkill_after, &mut child).await;
                    abort(stdin_task);
                    // Drop nothing silently: the reader tasks would otherwise
                    // run detached until the killed child's pipes hit EOF.
                    stdout_task.abort();
                    stderr_task.abort();
                    return Err(AppError::Cancelled);
                }
                _ = tokio::time::sleep(req.timeout) => {
                    Self::terminate_group(pid, req.sigkill_after, &mut child).await;
                    timed_out = true;
                }
            }

            // Join the reader tasks (the pipes are at EOF once the child exited
            // or was killed). Whatever was produced before a kill is captured.
            abort(stdin_task);
            let stdout = stdout_task.await.unwrap_or_default();
            let stderr = stderr_task.await.unwrap_or_default();

            // Recover the exit code. After `wait()` returned, `try_wait` returns
            // the cached status; after a timeout-kill it yields the
            // signal-terminated status (whose `code()` is `None`).
            let exit_code = match child.try_wait() {
                Ok(Some(status)) => status.code(),
                _ => None,
            };

            Ok(ProcessOutput {
                exit_code,
                stdout,
                stderr,
                timed_out,
            })
        }
    }

    /// Abort an optional spawned task (the stdin writer) without awaiting it.
    fn abort<T>(task: Option<tokio::task::JoinHandle<T>>) {
        if let Some(t) = task {
            t.abort();
        }
    }

    /// Spawn a task that reads an optional child pipe to a lossily-decoded
    /// String, so the read runs concurrently with the parent's `wait`.
    fn spawn_pipe_reader<R>(handle: Option<R>) -> tokio::task::JoinHandle<String>
    where
        R: tokio::io::AsyncRead + Unpin + Send + 'static,
    {
        tokio::spawn(async move { read_pipe(handle).await })
    }

    impl TokioProcessSpawn {
        /// SIGTERM the whole process group (`-pid`), wait up to `sigkill_after`,
        /// then SIGKILL the group (spec § 6 cancellation/timeout escalation).
        /// Falls back to killing just the child if the group signal is rejected.
        async fn terminate_group(
            pid: Option<i32>,
            sigkill_after: Duration,
            child: &mut tokio::process::Child,
        ) {
            if let Some(pid) = pid {
                // SAFETY: kill() with a negative pid targets the process group.
                unsafe {
                    libc::kill(-pid, libc::SIGTERM);
                }
                // Give the group up to `sigkill_after` to exit gracefully.
                tokio::select! {
                    _ = child.wait() => return,
                    _ = tokio::time::sleep(sigkill_after) => {}
                }
                // SAFETY: as above; SIGKILL the group.
                unsafe {
                    libc::kill(-pid, libc::SIGKILL);
                }
            }
            // Backstop: ensure the direct child is reaped (kill_on_drop also covers this).
            let _ = child.start_kill();
            let _ = child.wait().await;
        }
    }

    /// Read an optional child pipe to a String, lossily decoding non-UTF-8.
    async fn read_pipe<R: tokio::io::AsyncRead + Unpin>(handle: Option<R>) -> String {
        use tokio::io::AsyncReadExt;
        let Some(mut r) = handle else {
            return String::new();
        };
        let mut buf = Vec::new();
        let _ = r.read_to_end(&mut buf).await;
        String::from_utf8_lossy(&buf).into_owned()
    }
}

#[cfg(not(unix))]
mod unsupported {
    use super::*;

    /// Non-Unix stub: the process-group cancellation contract (spec § 6) is
    /// Unix-only. Cleanup degrades to a fallback (raw transcript) on these
    /// platforms; this keeps the crate building everywhere (CLAUDE.md).
    #[derive(Debug)]
    pub struct UnsupportedSpawn;

    #[async_trait]
    impl ProcessSpawn for UnsupportedSpawn {
        async fn run(
            &self,
            _req: &SpawnRequest,
            _cancel: &CancellationToken,
        ) -> Result<ProcessOutput> {
            Err(AppError::Cleanup(
                "claude CLI cleanup is only supported on Unix in v1".into(),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::snapshot::{FileSource, RecordingConfigSnapshot, ResolvedFileSnapshot};
    use std::sync::Mutex;

    /// Fake spawn: returns a scripted output (or error) and records the request.
    struct FakeSpawn {
        result: Mutex<Option<Result<ProcessOutput>>>,
        seen: Mutex<Vec<SpawnRequest>>,
    }
    impl FakeSpawn {
        fn returning(out: ProcessOutput) -> Arc<Self> {
            Arc::new(FakeSpawn {
                result: Mutex::new(Some(Ok(out))),
                seen: Mutex::new(Vec::new()),
            })
        }
        fn failing(err: AppError) -> Arc<Self> {
            Arc::new(FakeSpawn {
                result: Mutex::new(Some(Err(err))),
                seen: Mutex::new(Vec::new()),
            })
        }
        fn last(&self) -> SpawnRequest {
            self.seen.lock().unwrap().last().cloned().unwrap()
        }
    }
    #[async_trait]
    impl ProcessSpawn for FakeSpawn {
        async fn run(
            &self,
            req: &SpawnRequest,
            _cancel: &CancellationToken,
        ) -> Result<ProcessOutput> {
            self.seen.lock().unwrap().push(req.clone());
            self.result
                .lock()
                .unwrap()
                .take()
                .unwrap_or_else(|| Err(AppError::Cleanup("script exhausted".into())))
        }
    }

    fn out(code: Option<i32>, stdout: &str, timed_out: bool) -> ProcessOutput {
        ProcessOutput {
            exit_code: code,
            stdout: stdout.to_string(),
            stderr: String::new(),
            timed_out,
        }
    }

    fn snap_with(model: Option<&str>, vocab: Option<&str>) -> RecordingConfigSnapshot {
        let mut s = RecordingConfigSnapshot {
            claude_model: model.map(|m| m.to_string()),
            max_duration_ms: 300_000,
            beep_enabled: true,
            notification_enabled: true,
            ..Default::default()
        };
        if let Some(v) = vocab {
            s.vocabulary_files.push(ResolvedFileSnapshot {
                path: "/v".into(),
                source: FileSource::Local,
                contents: Some(v.to_string()),
                content_truncated: false,
            });
        }
        s
    }

    fn normal_input<'a>(raw: &'a str, snap: &'a RecordingConfigSnapshot) -> CleanupInput<'a> {
        CleanupInput {
            raw_transcript: raw,
            config_snapshot: snap,
            prompt_inputs: None,
            prior_clean: None,
            refinement_instructions: None,
            prior_output: None,
        }
    }
    fn correction_input<'a>(
        raw: &'a str,
        snap: &'a RecordingConfigSnapshot,
        prior: &'a str,
        instr: &'a str,
    ) -> CleanupInput<'a> {
        CleanupInput {
            raw_transcript: raw,
            config_snapshot: snap,
            prompt_inputs: None,
            prior_clean: Some(prior),
            refinement_instructions: Some(instr),
            prior_output: None,
        }
    }
    fn file_mode_input<'a>(
        raw: &'a str,
        snap: &'a RecordingConfigSnapshot,
        prior_output: &'a str,
    ) -> CleanupInput<'a> {
        CleanupInput {
            raw_transcript: raw,
            config_snapshot: snap,
            prompt_inputs: None,
            prior_clean: None,
            refinement_instructions: None,
            prior_output: Some(prior_output),
        }
    }

    fn backend(spawn: Arc<dyn ProcessSpawn>) -> ClaudeCliCleanup {
        ClaudeCliCleanup::with_spawn("/usr/local/bin/claude".into(), CleanupPolicy::default(), spawn)
    }

    // ---- assembly + model selection ----

    #[test]
    fn assemble_normal_uses_cleanup_system_prompt_and_template() {
        let snap = snap_with(Some("claude-sonnet-4-5"), Some("Shama"));
        let a = ClaudeCliCleanup::assemble(&normal_input("hello world", &snap));
        assert!(!a.is_correction);
        assert_eq!(a.system_prompt, CLEANUP_SYSTEM_PROMPT);
        assert_eq!(a.model.as_deref(), Some("claude-sonnet-4-5"));
        // The vocabulary file section is present (parity with build_cleanup_prompt).
        assert!(a.user_prompt.contains("<project-vocabulary>\nShama\n</project-vocabulary>"));
        assert!(a.user_prompt.contains("<transcription>\nhello world\n</transcription>"));
    }

    #[test]
    fn assemble_correction_uses_correction_prompt_when_instructions_present() {
        let snap = snap_with(None, None);
        let a = ClaudeCliCleanup::assemble(&correction_input(
            "raw text",
            &snap,
            "Prior clean.",
            "keep the ums",
        ));
        assert!(a.is_correction);
        assert_eq!(a.system_prompt, CORRECTION_SYSTEM_PROMPT);
        assert!(a.user_prompt.contains("Previous cleaned version:\n<previous-output>\nPrior clean."));
        assert!(a
            .user_prompt
            .contains("<refinement-instructions>\nkeep the ums\n</refinement-instructions>"));
        assert!(a.model.is_none());
    }

    #[test]
    fn assemble_file_mode_uses_file_mode_prompt_when_prior_output_present() {
        let snap = snap_with(Some("claude-sonnet-4-5"), Some("Shama"));
        let a = ClaudeCliCleanup::assemble(&file_mode_input(
            "next we ship it",
            &snap,
            "# Notes\n\nWe agreed to ship.",
        ));
        // File mode is NOT a correction (no `Failed` outcome semantics).
        assert!(!a.is_correction);
        assert_eq!(a.system_prompt, FILE_MODE_CLEANUP_SYSTEM_PROMPT);
        assert_eq!(a.model.as_deref(), Some("claude-sonnet-4-5"));
        // The prior-output block wraps the serve `context`, vocab section present.
        assert!(a
            .user_prompt
            .contains("Prior document content (continue from where this ends):\n<prior-output>\n# Notes\n\nWe agreed to ship.\n</prior-output>"));
        assert!(a.user_prompt.contains("<project-vocabulary>\nShama\n</project-vocabulary>"));
        assert!(a.user_prompt.contains("<transcription>\nnext we ship it\n</transcription>"));
    }

    #[test]
    fn assemble_empty_prior_output_stays_normal_mode() {
        // Parity with TS `isFileMode = !!priorOutput`: an empty string is falsy.
        let snap = snap_with(None, None);
        let input = CleanupInput {
            raw_transcript: "hello",
            config_snapshot: &snap,
            prompt_inputs: None,
            prior_clean: None,
            refinement_instructions: None,
            prior_output: Some(""),
        };
        let a = ClaudeCliCleanup::assemble(&input);
        assert_eq!(a.system_prompt, CLEANUP_SYSTEM_PROMPT);
        assert!(!a.user_prompt.contains("<prior-output>"));
    }

    #[test]
    fn assemble_correction_wins_over_prior_output() {
        // A correction request that also carried prior_output stays a correction.
        let snap = snap_with(None, None);
        let input = CleanupInput {
            raw_transcript: "raw",
            config_snapshot: &snap,
            prompt_inputs: None,
            prior_clean: Some("prior clean"),
            refinement_instructions: Some("tighten it"),
            prior_output: Some("some doc"),
        };
        let a = ClaudeCliCleanup::assemble(&input);
        assert!(a.is_correction);
        assert_eq!(a.system_prompt, CORRECTION_SYSTEM_PROMPT);
        assert!(!a.user_prompt.contains("<prior-output>"));
    }

    // ---- transport selection ----

    #[test]
    fn transport_is_argv_below_threshold_and_stdin_above() {
        let b = backend(FakeSpawn::returning(out(Some(0), "x", false)));
        let small = AssembledCleanup {
            system_prompt: "s".into(),
            user_prompt: "p".into(),
            model: None,
            is_correction: false,
        };
        assert_eq!(b.decide_transport(&small), Transport::Argv);

        let big = AssembledCleanup {
            system_prompt: "s".into(),
            user_prompt: "p".repeat(ARGV_TRANSPORT_MAX_BYTES + 1),
            model: None,
            is_correction: false,
        };
        assert_eq!(b.decide_transport(&big), Transport::Stdin);

        // Exactly at the threshold → still argv (≤, spec § 6).
        let exact = AssembledCleanup {
            system_prompt: String::new(),
            user_prompt: "p".repeat(ARGV_TRANSPORT_MAX_BYTES),
            model: None,
            is_correction: false,
        };
        assert_eq!(b.decide_transport(&exact), Transport::Argv);
    }

    #[test]
    fn argv_transport_puts_prompt_in_argv_no_stdin() {
        let b = backend(FakeSpawn::returning(out(Some(0), "x", false)));
        let a = AssembledCleanup {
            system_prompt: "SYS".into(),
            user_prompt: "USER PROMPT".into(),
            model: Some("m".into()),
            is_correction: false,
        };
        let req = b.build_spawn(&a, Transport::Argv);
        assert!(req.stdin_data.is_none());
        // -p value is the user prompt; system prompt + model present.
        let p_idx = req.args.iter().position(|s| s == "-p").unwrap();
        assert_eq!(req.args[p_idx + 1], "USER PROMPT");
        let sp_idx = req.args.iter().position(|s| s == "--system-prompt").unwrap();
        assert_eq!(req.args[sp_idx + 1], "SYS");
        assert_eq!(&req.args[req.args.len() - 2..], &["--model", "m"]);
    }

    #[test]
    fn stdin_transport_empties_p_and_pipes_prompt() {
        let b = backend(FakeSpawn::returning(out(Some(0), "x", false)));
        let a = AssembledCleanup {
            system_prompt: "SYS".into(),
            user_prompt: "BIG PROMPT BODY".into(),
            model: None,
            is_correction: false,
        };
        let req = b.build_spawn(&a, Transport::Stdin);
        // Prompt body goes to stdin; -p value is empty.
        assert_eq!(req.stdin_data.as_deref(), Some(b"BIG PROMPT BODY".as_slice()));
        let p_idx = req.args.iter().position(|s| s == "-p").unwrap();
        assert_eq!(req.args[p_idx + 1], "");
    }

    // ---- outcome mapping (normal) ----

    #[tokio::test]
    async fn normal_success_returns_ok_with_trimmed_stdout() {
        let b = backend(FakeSpawn::returning(out(Some(0), "  cleaned text\n", false)));
        let snap = snap_with(None, None);
        let outcome = b
            .clean(normal_input("raw", &snap), CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(outcome, CleanupOutcome::Ok { text: "cleaned text".into() });
    }

    #[tokio::test]
    async fn normal_nonzero_exit_falls_back_to_raw() {
        let b = backend(FakeSpawn::returning(out(Some(1), "", false)));
        let snap = snap_with(None, None);
        let outcome = b
            .clean(normal_input("raw transcript", &snap), CancellationToken::new())
            .await
            .unwrap();
        match outcome {
            CleanupOutcome::Fallback { text, error } => {
                assert_eq!(text, "raw transcript");
                assert!(error.contains("exited"));
            }
            other => panic!("expected Fallback, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn normal_empty_stdout_on_exit0_falls_back() {
        let b = backend(FakeSpawn::returning(out(Some(0), "   \n", false)));
        let snap = snap_with(None, None);
        let outcome = b
            .clean(normal_input("raw", &snap), CancellationToken::new())
            .await
            .unwrap();
        assert!(matches!(outcome, CleanupOutcome::Fallback { .. }));
    }

    #[tokio::test]
    async fn normal_spawn_failure_missing_binary_falls_back() {
        // FR-G5.5: missing claude binary degrades normal recording to raw text.
        let b = backend(FakeSpawn::failing(AppError::Cleanup("No such file".into())));
        let snap = snap_with(None, None);
        let outcome = b
            .clean(normal_input("raw here", &snap), CancellationToken::new())
            .await
            .unwrap();
        match outcome {
            CleanupOutcome::Fallback { text, error } => {
                assert_eq!(text, "raw here");
                assert!(error.contains("spawn failed"));
            }
            other => panic!("expected Fallback, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn normal_timeout_falls_back() {
        let b = backend(FakeSpawn::returning(out(None, "", true)));
        let snap = snap_with(None, None);
        let outcome = b
            .clean(normal_input("raw t", &snap), CancellationToken::new())
            .await
            .unwrap();
        match outcome {
            CleanupOutcome::Fallback { text, error } => {
                assert_eq!(text, "raw t");
                assert!(error.contains("timed out"));
            }
            other => panic!("expected Fallback, got {other:?}"),
        }
    }

    // ---- outcome mapping (correction) ----

    #[tokio::test]
    async fn correction_success_returns_ok() {
        let b = backend(FakeSpawn::returning(out(Some(0), "revised\n", false)));
        let snap = snap_with(None, None);
        let outcome = b
            .clean(correction_input("raw", &snap, "prior", "instr"), CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(outcome, CleanupOutcome::Ok { text: "revised".into() });
    }

    #[tokio::test]
    async fn correction_failure_maps_to_failed_not_fallback() {
        // Spec § 6: correction subprocess failure → CleanupOutcome::Failed.
        let b = backend(FakeSpawn::returning(out(Some(2), "", false)));
        let snap = snap_with(None, None);
        let outcome = b
            .clean(correction_input("raw", &snap, "prior", "instr"), CancellationToken::new())
            .await
            .unwrap();
        match outcome {
            CleanupOutcome::Failed { error } => assert!(error.contains("exited")),
            other => panic!("expected Failed, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn correction_timeout_maps_to_failed() {
        let b = backend(FakeSpawn::returning(out(None, "", true)));
        let snap = snap_with(None, None);
        let outcome = b
            .clean(correction_input("raw", &snap, "prior", "instr"), CancellationToken::new())
            .await
            .unwrap();
        assert!(matches!(outcome, CleanupOutcome::Failed { .. }));
    }

    // ---- cancellation ----

    #[tokio::test]
    async fn precancelled_returns_cancelled_without_spawning() {
        let spawn = FakeSpawn::returning(out(Some(0), "never", false));
        let b = backend(spawn.clone());
        let snap = snap_with(None, None);
        let cancel = CancellationToken::new();
        cancel.cancel();
        let err = b.clean(normal_input("raw", &snap), cancel).await;
        assert!(matches!(err, Err(AppError::Cancelled)));
        assert!(spawn.seen.lock().unwrap().is_empty(), "must not spawn when pre-cancelled");
    }

    #[tokio::test]
    async fn cooperative_cancel_from_spawn_propagates_cancelled() {
        let b = backend(FakeSpawn::failing(AppError::Cancelled));
        let snap = snap_with(None, None);
        let err = b
            .clean(normal_input("raw", &snap), CancellationToken::new())
            .await;
        assert!(matches!(err, Err(AppError::Cancelled)));
    }

    // ---- request plumbing ----

    #[tokio::test]
    async fn clean_passes_resolved_program_and_timeout_to_spawn() {
        let spawn = FakeSpawn::returning(out(Some(0), "ok", false));
        let b = backend(spawn.clone());
        let snap = snap_with(Some("claude-3-5"), None);
        b.clean(normal_input("raw", &snap), CancellationToken::new())
            .await
            .unwrap();
        let req = spawn.last();
        assert_eq!(req.program, "/usr/local/bin/claude");
        assert_eq!(req.timeout, DEFAULT_CLEANUP_TIMEOUT);
        assert_eq!(req.sigkill_after, DEFAULT_SIGKILL_AFTER);
        // model threaded through argv.
        assert_eq!(&req.args[req.args.len() - 2..], &["--model", "claude-3-5"]);
    }

    #[test]
    fn transport_as_str_is_stable() {
        assert_eq!(Transport::Argv.as_str(), "argv");
        assert_eq!(Transport::Stdin.as_str(), "stdin");
    }
}
