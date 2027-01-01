use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde::Deserialize;
use tempfile::{Builder, TempDir};

use super::{
    ExecutionOutcome, ExecutionPayload, LanguageEngine, LanguageSession, execution_timeout,
    run_version_command, wait_with_timeout,
};

pub struct PythonEngine {
    executable: PathBuf,
}

impl Default for PythonEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl PythonEngine {
    pub fn new() -> Self {
        let executable = resolve_python_binary();
        Self { executable }
    }

    fn binary(&self) -> &Path {
        &self.executable
    }

    fn run_command(&self) -> Command {
        Command::new(self.binary())
    }
}

impl LanguageEngine for PythonEngine {
    fn id(&self) -> &'static str {
        "python"
    }

    fn display_name(&self) -> &'static str {
        "Python"
    }

    fn aliases(&self) -> &[&'static str] {
        &["py", "python3", "py3"]
    }

    fn supports_sessions(&self) -> bool {
        true
    }

    fn validate(&self) -> Result<()> {
        let mut cmd = self.run_command();
        cmd.arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        cmd.status()
            .with_context(|| format!("failed to invoke {}", self.binary().display()))?
            .success()
            .then_some(())
            .ok_or_else(|| anyhow::anyhow!("{} is not executable", self.binary().display()))
    }

    fn toolchain_version(&self) -> Result<Option<String>> {
        let mut cmd = self.run_command();
        cmd.arg("--version");
        let context = format!("{}", self.binary().display());
        run_version_command(cmd, &context)
    }

    fn execute(&self, payload: &ExecutionPayload) -> Result<ExecutionOutcome> {
        let start = Instant::now();
        let timeout = execution_timeout();
        let mut cmd = self.run_command();
        let args = payload.args();
        let output = match payload {
            ExecutionPayload::Inline { code, .. } => {
                cmd.arg("-c")
                    .arg(code)
                    .args(args)
                    .stdin(Stdio::inherit())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped());
                let child = cmd
                    .spawn()
                    .with_context(|| format!("failed to start {}", self.binary().display()))?;
                wait_with_timeout(child, timeout)?
            }
            ExecutionPayload::File { path, .. } => {
                cmd.arg(path)
                    .args(args)
                    .stdin(Stdio::inherit())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped());
                let child = cmd
                    .spawn()
                    .with_context(|| format!("failed to start {}", self.binary().display()))?;
                wait_with_timeout(child, timeout)?
            }
            ExecutionPayload::Stdin { code, .. } => {
                cmd.arg("-")
                    .args(args)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped());
                let mut child = cmd.spawn().with_context(|| {
                    format!(
                        "failed to start {} for stdin execution",
                        self.binary().display()
                    )
                })?;
                if let Some(mut stdin) = child.stdin.take() {
                    stdin.write_all(code.as_bytes())?;
                    if !code.ends_with('\n') {
                        stdin.write_all(b"\n")?;
                    }
                    stdin.flush()?;
                }
                wait_with_timeout(child, timeout)?
            }
        };

        Ok(ExecutionOutcome {
            language: self.id().to_string(),
            exit_code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            duration: start.elapsed(),
        })
    }

    fn start_session(&self) -> Result<Box<dyn LanguageSession>> {
        Ok(Box::new(PythonSession::new(self.executable.clone())?))
    }
}

#[derive(Deserialize)]
struct WorkerReply {
    exit_code: i32,
    stdout: String,
    stderr: String,
}

struct PythonWorker {
    child: Child,
    stdin: ChildStdin,
    replies: Receiver<std::io::Result<String>>,
}

impl PythonWorker {
    fn start(executable: &Path, directory: &Path) -> Result<Self> {
        let mut child = Command::new(executable)
            .arg("-u")
            .arg("-c")
            .arg(include_str!("python_worker.py"))
            .current_dir(directory)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .context("failed to start persistent Python interpreter")?;

        let stdin = child.stdin.take().context("missing Python worker stdin")?;
        let stdout = child
            .stdout
            .take()
            .context("missing Python worker stdout")?;
        let (sender, replies) = mpsc::channel();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut line = String::new();
                match reader.read_line(&mut line) {
                    Ok(0) => break,
                    Ok(_) => {
                        if sender.send(Ok(line)).is_err() {
                            break;
                        }
                    }
                    Err(err) => {
                        let _ = sender.send(Err(err));
                        break;
                    }
                }
            }
        });

        Ok(Self {
            child,
            stdin,
            replies,
        })
    }

    fn send(&mut self, code: &str) -> Result<()> {
        serde_json::to_writer(&mut self.stdin, code)?;
        self.stdin.write_all(b"\n")?;
        self.stdin.flush()?;
        Ok(())
    }
}

impl Drop for PythonWorker {
    fn drop(&mut self) {
        // Do not leave an interpreter running after reset, timeout, or shutdown.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct PythonSession {
    executable: PathBuf,
    // Field order ensures the worker is stopped before its temporary directory is removed.
    worker: Option<PythonWorker>,
    dir: TempDir,
}

impl PythonSession {
    fn new(executable: PathBuf) -> Result<Self> {
        let dir = Builder::new()
            .prefix("run-python-repl")
            .tempdir()
            .context("failed to create temporary directory for python repl")?;
        let worker = PythonWorker::start(&executable, dir.path())?;
        Ok(Self {
            executable,
            dir,
            worker: Some(worker),
        })
    }

    fn outcome(
        exit_code: Option<i32>,
        stdout: String,
        stderr: String,
        duration: Duration,
    ) -> ExecutionOutcome {
        ExecutionOutcome {
            language: "python".to_string(),
            exit_code,
            stdout,
            stderr,
            duration,
        }
    }

    fn reset_state(&mut self) {
        self.worker.take();
    }

    fn failed_worker(&mut self, message: String, start: Instant) -> ExecutionOutcome {
        self.reset_state();
        Self::outcome(
            Some(1),
            String::new(),
            format!("{message}; Python session state was cleared.\n"),
            start.elapsed(),
        )
    }

    fn run_snippet(&mut self, code: &str) -> Result<ExecutionOutcome> {
        let start = Instant::now();
        let timeout = execution_timeout();
        if self.worker.is_none() {
            self.worker = Some(PythonWorker::start(&self.executable, self.dir.path())?);
        }
        let worker = self.worker.as_mut().expect("worker initialized");
        if let Err(err) = worker.send(code) {
            return Ok(self.failed_worker(format!("Python interpreter failed: {err}"), start));
        }

        let response = if timeout.is_zero() {
            worker
                .replies
                .recv()
                .map_err(|_| RecvTimeoutError::Disconnected)
        } else {
            worker
                .replies
                .recv_timeout(timeout.saturating_sub(start.elapsed()))
        };
        match response {
            Ok(Ok(line)) => match serde_json::from_str::<WorkerReply>(&line) {
                Ok(reply) => Ok(Self::outcome(
                    Some(reply.exit_code),
                    normalize_output(&reply.stdout),
                    normalize_output(&reply.stderr),
                    start.elapsed(),
                )),
                Err(err) => Ok(self
                    .failed_worker(format!("Invalid Python interpreter response: {err}"), start)),
            },
            Err(RecvTimeoutError::Timeout) => {
                self.reset_state();
                Ok(Self::outcome(
                    Some(124),
                    String::new(),
                    format!(
                        "Execution timed out after {}s; Python session state was cleared.\n",
                        timeout.as_secs()
                    ),
                    start.elapsed(),
                ))
            }
            Ok(Err(err)) => {
                Ok(self.failed_worker(format!("Python interpreter output failed: {err}"), start))
            }
            Err(RecvTimeoutError::Disconnected) => Ok(
                self.failed_worker("Python interpreter stopped unexpectedly".to_string(), start)
            ),
        }
    }
}

impl LanguageSession for PythonSession {
    fn language_id(&self) -> &str {
        "python"
    }

    fn eval(&mut self, code: &str) -> Result<ExecutionOutcome> {
        let trimmed = code.trim();
        if trimmed.is_empty() {
            return Ok(Self::outcome(
                None,
                String::new(),
                String::new(),
                Duration::default(),
            ));
        }
        if trimmed.eq_ignore_ascii_case(":reset") {
            self.reset_state();
            return Ok(Self::outcome(
                None,
                String::new(),
                String::new(),
                Duration::default(),
            ));
        }
        if trimmed.eq_ignore_ascii_case(":help") {
            return Ok(Self::outcome(
                None,
                "Python commands:\n  :reset - clear session state\n  :help  - show this message\n"
                    .to_string(),
                String::new(),
                Duration::default(),
            ));
        }
        self.run_snippet(code)
    }

    fn shutdown(&mut self) -> Result<()> {
        self.reset_state();
        Ok(())
    }
}

pub(super) fn resolve_python_binary() -> PathBuf {
    let candidates = ["python3", "python", "py"]; // windows py launcher
    for name in candidates {
        if let Ok(path) = which::which(name) {
            return path;
        }
    }
    PathBuf::from("python3")
}

fn normalize_output(output: &str) -> String {
    output.replace("\r\n", "\n").replace('\r', "")
}
