//! Claude transport: execute the pipeline's exact prepared request. The caller
//! owns fallback/correction policy; this module owns the entire process lifetime.
use crate::backends::{CleanupBackend, PreparedCleanup};
use crate::error::{AppError, Result};
use crate::prompts::build_claude_argv;
use async_trait::async_trait;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

pub const ARGV_TRANSPORT_MAX_BYTES: usize = 256 * 1024;
pub const DEFAULT_CLEANUP_TIMEOUT: Duration = Duration::from_secs(180);
pub const DEFAULT_SIGKILL_AFTER: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Transport {
    Argv,
    Stdin,
}
impl Transport {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Argv => "argv",
            Self::Stdin => "stdin",
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CleanupPolicy {
    pub timeout: Duration,
    pub sigkill_after: Duration,
    pub argv_max_bytes: usize,
}
impl Default for CleanupPolicy {
    fn default() -> Self {
        Self {
            timeout: DEFAULT_CLEANUP_TIMEOUT,
            sigkill_after: DEFAULT_SIGKILL_AFTER,
            argv_max_bytes: ARGV_TRANSPORT_MAX_BYTES,
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpawnRequest {
    pub program: String,
    pub args: Vec<String>,
    pub stdin_data: Option<Vec<u8>>,
    pub timeout: Duration,
    pub sigkill_after: Duration,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessOutput {
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}
#[async_trait]
pub trait ProcessSpawn: Send + Sync {
    async fn run(&self, req: &SpawnRequest, cancel: &CancellationToken) -> Result<ProcessOutput>;
}
pub struct ClaudeCliCleanup {
    claude_path: String,
    policy: CleanupPolicy,
    spawn: Arc<dyn ProcessSpawn>,
}
impl ClaudeCliCleanup {
    pub fn new(claude_path: String, policy: CleanupPolicy) -> Self {
        Self::with_spawn(claude_path, policy, default_spawn())
    }
    pub fn with_spawn(
        claude_path: String,
        policy: CleanupPolicy,
        spawn: Arc<dyn ProcessSpawn>,
    ) -> Self {
        Self {
            claude_path,
            policy,
            spawn,
        }
    }
    pub fn decide_transport(&self, input: &PreparedCleanup) -> Transport {
        // Linux limits EACH argument to 32 pages, independently of ARG_MAX.
        if cfg!(target_os = "linux")
            || input.user_prompt.len() + input.system_prompt.len() > self.policy.argv_max_bytes
        {
            Transport::Stdin
        } else {
            Transport::Argv
        }
    }
    fn build_spawn(&self, input: &PreparedCleanup, transport: Transport) -> SpawnRequest {
        let (prompt, stdin_data) = match transport {
            Transport::Argv => (input.user_prompt.as_str(), None),
            Transport::Stdin => ("", Some(input.user_prompt.as_bytes().to_vec())),
        };
        SpawnRequest {
            program: self.claude_path.clone(),
            args: build_claude_argv(prompt, &input.system_prompt, input.model.as_deref()),
            stdin_data,
            timeout: self.policy.timeout,
            sigkill_after: self.policy.sigkill_after,
        }
    }
}
/// Say why Claude stopped. The CLI reports failures such as an expired login or
/// a usage limit on stdout, so both streams are read; the first line is enough to
/// act on and cannot carry a whole prompt into the logs.
fn describe_exit(output: &ProcessOutput) -> String {
    const MAX_CHARS: usize = 160;
    let reason = [&output.stderr, &output.stdout]
        .into_iter()
        .flat_map(|stream| stream.lines())
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| line.chars().take(MAX_CHARS).collect::<String>())
        .unwrap_or_else(|| "no output".into());
    match output.exit_code {
        Some(code) => format!("claude exited with code {code}: {reason}"),
        None => format!("claude was stopped by a signal: {reason}"),
    }
}
#[async_trait]
impl CleanupBackend for ClaudeCliCleanup {
    async fn clean(&self, input: &PreparedCleanup, cancel: CancellationToken) -> Result<String> {
        if cancel.is_cancelled() {
            return Err(AppError::Cancelled);
        }
        let transport = self.decide_transport(input);
        tracing::debug!(transport = transport.as_str(), operation = ?input.operation, prompt_bytes = input.user_prompt.len(), "cleanup request");
        let output = self
            .spawn
            .run(&self.build_spawn(input, transport), &cancel)
            .await?;
        if output.timed_out {
            return Err(AppError::Cleanup("claude cleanup timed out".into()));
        }
        if output.exit_code != Some(0) {
            return Err(AppError::Cleanup(describe_exit(&output)));
        }
        let text = output.stdout.trim();
        if text.is_empty() {
            return Err(AppError::Cleanup("claude produced empty output".into()));
        }
        Ok(text.into())
    }
}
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
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::process::Command;

    pub struct TokioProcessSpawn;

    /// Kill the group if the runner itself is dropped. Normal completion disarms
    /// it only after all owned pipes have reached EOF.
    struct ProcessGroup(Option<i32>);
    impl ProcessGroup {
        fn signal(&self, signal: i32) {
            if let Some(pid) = self.0 {
                // SAFETY: setsid made this owned child's pid its process-group id.
                unsafe {
                    libc::kill(-pid, signal);
                }
            }
        }
    }
    impl Drop for ProcessGroup {
        fn drop(&mut self) {
            self.signal(libc::SIGKILL);
        }
    }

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
            // SAFETY: setsid is async-signal-safe and runs in the child before exec.
            unsafe {
                cmd.pre_exec(|| {
                    if libc::setsid() == -1 {
                        Err(std::io::Error::last_os_error())
                    } else {
                        Ok(())
                    }
                });
            }
            let mut child = cmd
                .spawn()
                .map_err(|e| AppError::Cleanup(format!("spawn {}: {e}", req.program)))?;
            let mut group = ProcessGroup(child.id().map(|p| p as i32));
            let mut stdin = child.stdin.take();
            let stdout = child.stdout.take();
            let stderr = child.stderr.take();
            // These futures own their pipes and are polled together. They are
            // dropped together on cancellation; no reader/writer tasks detach.
            let write = async {
                if let (Some(pipe), Some(data)) = (stdin.as_mut(), req.stdin_data.as_ref()) {
                    pipe.write_all(data).await?;
                    pipe.shutdown().await?;
                }
                drop(stdin);
                Ok::<_, std::io::Error>(())
            };
            let deadline = tokio::time::Instant::now() + req.timeout;
            let completed = {
                let operation = async {
                    let (status, written, stdout, stderr) =
                        tokio::join!(child.wait(), write, read_pipe(stdout), read_pipe(stderr));
                    Ok::<_, std::io::Error>((status?, written, stdout?, stderr?))
                };
                tokio::pin!(operation);
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => None,
                    result = &mut operation => Some(result),
                    _ = tokio::time::sleep_until(deadline) => None,
                }
            };
            if let Some(result) = completed {
                let (status, written, stdout, stderr) =
                    result.map_err(|e| AppError::Cleanup(e.to_string()))?;
                // A failed process may close stdin early; its status owns that
                // diagnostic. Successful cleanup must have received all input.
                if status.success() {
                    written.map_err(|e| AppError::Cleanup(format!("stdin: {e}")))?;
                }
                group.0 = None;
                return Ok(ProcessOutput {
                    exit_code: status.code(),
                    stdout,
                    stderr,
                    timed_out: false,
                });
            }
            group.signal(libc::SIGTERM);
            tokio::time::sleep(req.sigkill_after).await;
            group.signal(libc::SIGKILL);
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_secs(1), child.wait()).await;
            if cancel.is_cancelled() {
                Err(AppError::Cancelled)
            } else {
                Ok(ProcessOutput {
                    exit_code: None,
                    stdout: String::new(),
                    stderr: String::new(),
                    timed_out: true,
                })
            }
        }
    }
    async fn read_pipe<R: tokio::io::AsyncRead + Unpin>(
        pipe: Option<R>,
    ) -> std::io::Result<String> {
        let Some(mut pipe) = pipe else {
            return Ok(String::new());
        };
        let mut bytes = Vec::new();
        pipe.read_to_end(&mut bytes).await?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }
}
#[cfg(not(unix))]
mod unsupported {
    use super::*;
    pub struct UnsupportedSpawn;
    #[async_trait]
    impl ProcessSpawn for UnsupportedSpawn {
        async fn run(&self, _: &SpawnRequest, _: &CancellationToken) -> Result<ProcessOutput> {
            Err(AppError::Cleanup("cleanup requires Unix".into()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actor::pipeline::{
        assemble_correction_prompts, assemble_field_prompts, assemble_normal_prompts, PromptSet,
    };
    use crate::domain::field::FieldContext;
    use crate::domain::snapshot::{FileSource, RecordingConfigSnapshot, ResolvedFileSnapshot};
    use crate::prompts::keywords::Keywords;
    use std::sync::Mutex;
    struct FakeSpawn {
        result: Mutex<Option<Result<ProcessOutput>>>,
        seen: Mutex<Vec<SpawnRequest>>,
    }
    #[async_trait]
    impl ProcessSpawn for FakeSpawn {
        async fn run(&self, req: &SpawnRequest, _: &CancellationToken) -> Result<ProcessOutput> {
            self.seen.lock().unwrap().push(req.clone());
            self.result.lock().unwrap().take().unwrap()
        }
    }
    fn backend(result: Result<ProcessOutput>, cap: usize) -> (ClaudeCliCleanup, Arc<FakeSpawn>) {
        let fake = Arc::new(FakeSpawn {
            result: Mutex::new(Some(result)),
            seen: Mutex::new(vec![]),
        });
        (
            ClaudeCliCleanup::with_spawn(
                "claude".into(),
                CleanupPolicy {
                    argv_max_bytes: cap,
                    ..Default::default()
                },
                fake.clone(),
            ),
            fake,
        )
    }
    fn output() -> ProcessOutput {
        ProcessOutput {
            exit_code: Some(0),
            stdout: " cleaned \n".into(),
            stderr: String::new(),
            timed_out: false,
        }
    }
    fn snapshot() -> RecordingConfigSnapshot {
        RecordingConfigSnapshot {
            claude_model: Some("clipboard-model".into()),
            shell_claude_model: Some("shell-model".into()),
            shell_instructions_files: vec![ResolvedFileSnapshot {
                path: "/shell".into(),
                source: FileSource::Local,
                contents: Some("shell-only instructions".into()),
                content_truncated: false,
            }],
            ..Default::default()
        }
    }
    #[tokio::test]
    async fn sends_prepared_shell_prompts_and_model() {
        let snap = snapshot();
        for prompts in [
            assemble_normal_prompts(&snap, PromptSet::Shell, "raw", Keywords::default()),
            assemble_correction_prompts(&snap, PromptSet::Shell, "raw", "prior", "refine"),
            assemble_field_prompts(
                &snap,
                &FieldContext::from_json(r#"{"field":{"label":"Name","format":"title"}}"#).unwrap(),
                "raw",
                Keywords::default(),
            ),
        ] {
            let persisted = prompts.to_persisted(&snap, &[]);
            let (backend, fake) = backend(Ok(output()), usize::MAX);
            assert_eq!(
                backend
                    .clean(&prompts.cleanup, CancellationToken::new())
                    .await
                    .unwrap(),
                "cleaned"
            );
            let seen = fake.seen.lock().unwrap();
            let req = &seen[0];
            let sent = req
                .stdin_data
                .as_ref()
                .map(|b| String::from_utf8(b.clone()).unwrap())
                .unwrap_or_else(|| req.args[1].clone());
            assert_eq!(sent, persisted.cleanup_prompt);
            assert!(req.args.contains(&persisted.cleanup_system_prompt));
            assert!(req.args.contains(prompts.cleanup.model.as_ref().unwrap()));
        }
    }
    #[tokio::test]
    async fn large_prompt_goes_to_stdin_with_identical_flags() {
        let input =
            assemble_normal_prompts(&snapshot(), PromptSet::Shell, "raw", Keywords::default())
                .cleanup;
        let (backend, fake) = backend(Ok(output()), 1);
        backend
            .clean(&input, CancellationToken::new())
            .await
            .unwrap();
        let seen = fake.seen.lock().unwrap();
        assert_eq!(
            seen[0].stdin_data.as_deref(),
            Some(input.user_prompt.as_bytes())
        );
        assert_eq!(
            seen[0].args,
            build_claude_argv("", &input.system_prompt, input.model.as_deref())
        );
    }
    #[tokio::test]
    async fn transport_reports_failures_without_selecting_fallback_policy() {
        let input =
            assemble_normal_prompts(&snapshot(), PromptSet::Shell, "raw", Keywords::default())
                .cleanup;
        let mut nonzero = output();
        nonzero.exit_code = Some(1);
        let mut empty = output();
        empty.stdout.clear();
        let mut timeout = output();
        timeout.timed_out = true;
        for result in [
            Ok(nonzero),
            Ok(empty),
            Ok(timeout),
            Err(AppError::Cleanup("spawn failed".into())),
        ] {
            let (backend, _) = backend(result, 8192);
            assert!(matches!(
                backend.clean(&input, CancellationToken::new()).await,
                Err(AppError::Cleanup(_))
            ));
        }
        let (backend, _) = backend(Err(AppError::Cancelled), 8192);
        assert!(matches!(
            backend.clean(&input, CancellationToken::new()).await,
            Err(AppError::Cancelled)
        ));
    }
    #[test]
    fn a_failed_exit_quotes_the_first_line_claude_printed() {
        let mut failed = output();
        failed.exit_code = Some(1);
        failed.stdout = "\nClaude usage limit reached\nsecond line".into();
        assert_eq!(
            describe_exit(&failed),
            "claude exited with code 1: Claude usage limit reached"
        );
        failed.stderr = "x".repeat(500);
        assert!(describe_exit(&failed).len() < 200);
        failed.stdout.clear();
        failed.stderr.clear();
        failed.exit_code = None;
        assert_eq!(
            describe_exit(&failed),
            "claude was stopped by a signal: no output"
        );
    }
    #[cfg(unix)]
    async fn descendant_fixture(cancel_after: Option<Duration>) -> Result<ProcessOutput> {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let req = SpawnRequest {
            program: "/bin/sh".into(),
            args: vec![
                "-c".into(),
                format!(
                    "echo $$ > '{}'; (trap '' TERM; sleep 10) & exit 0",
                    pid_file.display()
                ),
            ],
            stdin_data: None,
            timeout: Duration::from_millis(150),
            sigkill_after: Duration::from_millis(30),
        };
        let cancel = CancellationToken::new();
        let cancel_future = async {
            if let Some(delay) = cancel_after {
                tokio::time::sleep(delay).await;
                cancel.cancel();
            }
        };
        let run = tokio::time::timeout(
            Duration::from_secs(1),
            unix_spawn::TokioProcessSpawn.run(&req, &cancel),
        );
        let (result, _) = tokio::join!(run, cancel_future);
        if let Ok(pid) = std::fs::read_to_string(pid_file) {
            unsafe {
                libc::kill(-pid.trim().parse::<i32>().unwrap(), libc::SIGKILL);
            }
        }
        assert!(
            result.is_ok(),
            "deadline/cancel must include descendant pipe readers after leader exit"
        );
        result.unwrap()
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn deadline_covers_descendant_pipes_after_leader_exit() {
        assert!(descendant_fixture(None).await.unwrap().timed_out);
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn cancellation_covers_descendant_pipes_after_leader_exit() {
        assert!(matches!(
            descendant_fixture(Some(Duration::from_millis(80))).await,
            Err(AppError::Cancelled)
        ));
    }
}
