mod bash;
mod c;
mod cpp;
mod crystal;
mod csharp;
mod dart;
mod elixir;
mod go;
mod groovy;
mod haskell;
mod java;
mod javascript;
mod julia;
mod kotlin;
mod lua;
mod nim;
mod perl;
mod php;
mod python;
mod r;
mod ruby;
mod rust;
mod swift;
mod typescript;
mod zig;

use std::borrow::Cow;
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::cli::InputSource;
use crate::language::{LanguageSpec, canonical_language_id};

// ---------------------------------------------------------------------------
// Compilation cache: hash source code -> reuse compiled binaries
// ---------------------------------------------------------------------------

static SCCACHE_INIT: OnceLock<()> = OnceLock::new();
static SCCACHE_READY: AtomicBool = AtomicBool::new(false);
static PERF_COUNTERS: LazyLock<Mutex<HashMap<String, u64>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Hash source code for cache lookup.
pub fn hash_source(source: &str) -> u64 {
    let digest = blake3::hash(source.as_bytes());
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&digest.as_bytes()[..8]);
    u64::from_le_bytes(bytes)
}

fn perf_file_path() -> PathBuf {
    std::env::temp_dir().join("run-perf-counters.csv")
}

fn read_perf_file() -> HashMap<String, u64> {
    let path = perf_file_path();
    let Ok(text) = std::fs::read_to_string(path) else {
        return HashMap::new();
    };
    let mut map = HashMap::new();
    for line in text.lines() {
        if let Some((key, value)) = line.split_once(',')
            && let Ok(parsed) = value.parse::<u64>()
        {
            map.insert(key.to_string(), parsed);
        }
    }
    map
}

fn write_perf_file(map: &HashMap<String, u64>) {
    let mut rows = map.iter().collect::<Vec<_>>();
    rows.sort_by(|a, b| a.0.cmp(b.0));
    let mut buf = String::new();
    for (key, value) in rows {
        buf.push_str(key);
        buf.push(',');
        buf.push_str(&value.to_string());
        buf.push('\n');
    }
    let _ = std::fs::write(perf_file_path(), buf);
}

/// Look up a cached binary for the given language namespace + source hash.
/// Returns Some(path) if a valid cached binary exists.
pub fn cache_lookup(namespace: &str, source_hash: u64) -> Option<PathBuf> {
    crate::cache::lookup(namespace, source_hash)
}

/// Store a compiled binary in the cache. Copies the binary to the cache directory.
pub fn cache_store(namespace: &str, source_hash: u64, binary: &Path) -> Option<PathBuf> {
    crate::cache::store(namespace, source_hash, binary)
}

/// Execute a cached binary, returning the Output. Returns None if no cache entry.
pub fn try_cached_execution(namespace: &str, source_hash: u64) -> Option<std::process::Output> {
    let cached = cache_lookup(namespace, source_hash)?;
    let mut cmd = std::process::Command::new(&cached);
    cmd.stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .stdin(std::process::Stdio::inherit());
    cmd.output().ok()
}

/// Build a compiler command with optional daemon/cache wrappers.
///
/// Behavior controlled by RUN_COMPILER_DAEMON:
/// - off: use raw compiler
/// - ccache: force ccache wrapper
/// - sccache: force sccache wrapper
/// - auto (default): prefer sccache, then ccache, else raw compiler
pub fn compiler_command(compiler: &Path) -> Command {
    let mode = std::env::var("RUN_COMPILER_DAEMON")
        .unwrap_or_else(|_| "adaptive".to_string())
        .to_ascii_lowercase();
    if mode == "off" {
        perf_record("global", "compiler.raw");
        return Command::new(compiler);
    }

    let want_sccache = mode == "sccache" || mode == "auto" || mode == "adaptive";
    if want_sccache && let Ok(sccache) = which::which("sccache") {
        if mode == "adaptive" && !SCCACHE_READY.load(Ordering::Relaxed) {
            let _ = SCCACHE_INIT.get_or_init(|| {
                let sccache_clone = sccache.clone();
                std::thread::spawn(move || {
                    let ready = std::process::Command::new(&sccache_clone)
                        .arg("--start-server")
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status()
                        .is_ok_and(|s| s.success());
                    if ready {
                        SCCACHE_READY.store(true, Ordering::Relaxed);
                    }
                });
            });
            perf_record("global", "compiler.raw.adaptive_warmup");
            return Command::new(compiler);
        }
        let _ = SCCACHE_INIT.get_or_init(|| {
            let ready = std::process::Command::new(&sccache)
                .arg("--start-server")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            if ready {
                SCCACHE_READY.store(true, Ordering::Relaxed);
            }
        });
        let mut cmd = Command::new(sccache);
        cmd.arg(compiler);
        perf_record("global", "compiler.sccache");
        return cmd;
    }

    let want_ccache = mode == "ccache" || mode == "auto" || mode == "adaptive";
    if want_ccache && let Ok(ccache) = which::which("ccache") {
        let mut cmd = Command::new(ccache);
        cmd.arg(compiler);
        perf_record("global", "compiler.ccache");
        return cmd;
    }

    perf_record("global", "compiler.raw.fallback");
    Command::new(compiler)
}

pub fn perf_record(language: &str, event: &str) {
    let key = format!("{language}.{event}");
    if let Ok(mut counters) = PERF_COUNTERS.lock() {
        let entry = counters.entry(key).or_insert(0);
        *entry += 1;
        let mut disk = read_perf_file();
        let disk_entry = disk.entry(language.to_string() + "." + event).or_insert(0);
        *disk_entry += 1;
        write_perf_file(&disk);
    }
}

pub fn perf_snapshot() -> Vec<(String, u64)> {
    let disk = read_perf_file();
    let mut rows = if !disk.is_empty() {
        disk.into_iter().collect::<Vec<_>>()
    } else if let Ok(counters) = PERF_COUNTERS.lock() {
        counters
            .iter()
            .map(|(k, v)| (k.clone(), *v))
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    rows
}

pub fn perf_reset() {
    if let Ok(mut counters) = PERF_COUNTERS.lock() {
        counters.clear();
    }
    let _ = std::fs::remove_file(perf_file_path());
}

/// Return the configured execution timeout.
///
/// Zero means no timeout. `RUN_TIMEOUT_SECS` overrides config and CLI settings.
pub fn execution_timeout() -> Duration {
    let secs = crate::runtime::timeout_secs();
    Duration::from_secs(secs)
}

/// Execute a command with captured stdout/stderr and an execution timeout.
/// If provided, source is fed via a temporary file followed by EOF; this avoids
/// writing to a full stdin pipe before the timeout can begin.
pub fn run_with_timeout(
    cmd: &mut Command,
    timeout: Duration,
    source: Option<&str>,
) -> Result<Output> {
    let input = if let Some(source) = source {
        let mut input = tempfile::tempfile().context("create stdin source file")?;
        input.write_all(source.as_bytes())?;
        if !source.ends_with('\n') {
            input.write_all(b"\n")?;
        }
        input.seek(SeekFrom::Start(0))?;
        Some(input)
    } else {
        None
    };
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    if let Some(input) = input {
        cmd.stdin(Stdio::from(input));
    }
    let spawned = cmd
        .spawn()
        .with_context(|| format!("failed to start {}", cmd.get_program().to_string_lossy()));
    // Drop the Command's own descriptor copies, including on spawn failure.
    cmd.stdout(Stdio::inherit()).stderr(Stdio::inherit());
    if source.is_some() {
        cmd.stdin(Stdio::inherit());
    }
    wait_with_timeout(spawned?, timeout)
}

// Poll pipe readiness rather than blocking a Rust worker on read_to_end. There
// is exactly one reader per captured pipe, so a Windows peek followed by a
// bounded read cannot race with another local reader.
#[cfg(unix)]
mod pipe_readiness {
    use std::io::{self, Read};
    use std::os::fd::AsRawFd;

    pub(super) trait Pipe: Read + AsRawFd {}
    impl<T: Read + AsRawFd> Pipe for T {}

    pub(super) fn prepare(pipe: &impl Pipe) -> io::Result<()> {
        let fd = pipe.as_raw_fd();
        // SAFETY: fd is a live borrowed pipe descriptor; fcntl does not take ownership.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if flags == -1 {
            return Err(io::Error::last_os_error());
        }
        if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(super) fn available(pipe: &impl Pipe) -> io::Result<usize> {
        let mut bytes: libc::c_int = 0;
        loop {
            // SAFETY: FIONREAD writes one c_int into a valid pointer; fd is live.
            if unsafe { libc::ioctl(pipe.as_raw_fd(), libc::FIONREAD, &mut bytes) } != -1 {
                return Ok(bytes.max(0) as usize);
            }
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::Interrupted {
                return Err(err);
            }
        }
    }
}

#[cfg(windows)]
mod pipe_readiness {
    use std::io::{self, Read};
    use std::os::windows::io::AsRawHandle;
    use std::ptr::null_mut;
    use windows_sys::Win32::Foundation::{ERROR_BROKEN_PIPE, ERROR_PIPE_NOT_CONNECTED};
    use windows_sys::Win32::System::Pipes::PeekNamedPipe;

    pub(super) trait Pipe: Read + AsRawHandle {}
    impl<T: Read + AsRawHandle> Pipe for T {}

    pub(super) fn prepare(_pipe: &impl Pipe) -> io::Result<()> {
        Ok(())
    }

    pub(super) fn available(pipe: &impl Pipe) -> io::Result<usize> {
        let mut bytes = 0u32;
        // SAFETY: the handle is borrowed and live; only the byte-count output
        // pointer is non-null and points to an initialized u32.
        let ok = unsafe {
            PeekNamedPipe(
                pipe.as_raw_handle().cast(),
                null_mut(),
                0,
                null_mut(),
                &mut bytes,
                null_mut(),
            )
        };
        if ok == 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error().is_some_and(|code| {
                code == ERROR_BROKEN_PIPE as i32 || code == ERROR_PIPE_NOT_CONNECTED as i32
            }) {
                return Ok(0);
            }
            return Err(err);
        }
        Ok(bytes as usize)
    }
}

#[cfg(not(any(unix, windows)))]
mod pipe_readiness {
    use std::io::{self, Read};
    pub(super) trait Pipe: Read {}
    impl<T: Read> Pipe for T {}
    pub(super) fn prepare(_pipe: &impl Pipe) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "timeout-aware capture requires Unix or Windows",
        ))
    }
    pub(super) fn available(_pipe: &impl Pipe) -> io::Result<usize> {
        Ok(0)
    }
}

fn available(pipe: Option<&impl pipe_readiness::Pipe>) -> std::io::Result<usize> {
    pipe.map_or(Ok(0), pipe_readiness::available)
}

fn drain_available(
    pipe: Option<&mut impl pipe_readiness::Pipe>,
    output: &mut Vec<u8>,
    mut count: usize,
) -> std::io::Result<usize> {
    let Some(pipe) = pipe else {
        return Ok(0);
    };
    let mut buffer = [0u8; 8192];
    let initial = count;
    while count > 0 {
        let limit = count.min(buffer.len());
        match pipe.read(&mut buffer[..limit]) {
            Ok(0) => break,
            Ok(read) => {
                output.extend_from_slice(&buffer[..read]);
                count -= read;
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
    Ok(initial - count)
}

/// Wait for a child process while draining stdout and stderr without reader
/// threads. This retains the original public API. The timeout kills and reaps
/// the direct child, not descendants. On direct-child exit, drain the bytes
/// already buffered and close the readers, so an inherited handle cannot delay
/// the result or continue accumulating memory or temporary output files.
pub fn wait_with_timeout(mut child: Child, timeout: Duration) -> Result<Output> {
    let start = Instant::now();
    let poll_interval = Duration::from_millis(10);
    // Drop any pipe-owned stdin so a child waiting for EOF can complete. A
    // caller supplying data can take the ChildStdin before calling this helper.
    drop(child.stdin.take());
    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();

    let result = (|| -> Result<Output> {
        if let Some(pipe) = &stdout_pipe {
            pipe_readiness::prepare(pipe)?;
        }
        if let Some(pipe) = &stderr_pipe {
            pipe_readiness::prepare(pipe)?;
        }
        loop {
            if let Some(status) = child.try_wait()? {
                // Snapshot both pipe sizes after the direct child exits. Draining
                // until EOF could wait forever for a descendant holding a writer.
                let stdout_len = available(stdout_pipe.as_ref())?;
                let stderr_len = available(stderr_pipe.as_ref())?;
                drain_available(stdout_pipe.as_mut(), &mut stdout, stdout_len)?;
                drain_available(stderr_pipe.as_mut(), &mut stderr, stderr_len)?;
                return Ok(Output {
                    status,
                    stdout,
                    stderr,
                });
            }
            if !timeout.is_zero() && start.elapsed() >= timeout {
                bail!(
                    "Execution timed out after {}",
                    if timeout.as_secs() > 0 {
                        format!("{}s", timeout.as_secs())
                    } else {
                        format!("{:?}", timeout)
                    }
                );
            }
            // Bound each drain pass and alternate streams to avoid starvation
            // and guarantee a deadline check even with continuously busy pipes.
            const MAX_CHUNK: usize = 64 * 1024;
            let stdout_len = available(stdout_pipe.as_ref())?.min(MAX_CHUNK);
            let stderr_len = available(stderr_pipe.as_ref())?.min(MAX_CHUNK);
            let read_stdout = drain_available(stdout_pipe.as_mut(), &mut stdout, stdout_len)?;
            let read_stderr = drain_available(stderr_pipe.as_mut(), &mut stderr, stderr_len)?;
            if read_stdout == 0 && read_stderr == 0 {
                let sleep = if timeout.is_zero() {
                    poll_interval
                } else {
                    poll_interval.min(timeout.saturating_sub(start.elapsed()))
                };
                std::thread::sleep(sleep);
            }
        }
    })();
    if result.is_err() {
        // On timeout or any IO error, close both readers and always reap the
        // direct child. Descendants can no longer keep Run's output alive.
        drop(stdout_pipe);
        drop(stderr_pipe);
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

pub use bash::BashEngine;
pub use c::CEngine;
pub use cpp::CppEngine;
pub use crystal::CrystalEngine;
pub use csharp::CSharpEngine;
pub use dart::DartEngine;
pub use elixir::ElixirEngine;
pub use go::GoEngine;
pub use groovy::GroovyEngine;
pub use haskell::HaskellEngine;
pub use java::JavaEngine;
pub use javascript::JavascriptEngine;
pub use julia::JuliaEngine;
pub use kotlin::KotlinEngine;
pub use lua::LuaEngine;
pub use nim::NimEngine;
pub use perl::PerlEngine;
pub use php::PhpEngine;
pub use python::PythonEngine;
pub use r::REngine;
pub use ruby::RubyEngine;
pub use rust::RustEngine;
pub use swift::SwiftEngine;
pub use typescript::TypeScriptEngine;
pub use zig::ZigEngine;

/// Stateful interactive execution context for one language engine.
pub trait LanguageSession {
    fn language_id(&self) -> &str;
    fn eval(&mut self, code: &str) -> Result<ExecutionOutcome>;
    fn shutdown(&mut self) -> Result<()>;
}

/// Runtime adapter for a supported programming language.
///
/// Implementors validate a real local toolchain, execute one-shot payloads,
/// and optionally create a persistent [`LanguageSession`] for REPL use.
///
/// # Example
///
/// ```ignore
/// use anyhow::Result;
/// use run::engine::{ExecutionOutcome, ExecutionPayload, LanguageEngine};
///
/// struct ToyEngine;
///
/// impl LanguageEngine for ToyEngine {
///     fn id(&self) -> &'static str { "toy" }
///     fn display_name(&self) -> &'static str { "Toy" }
///
///     fn validate(&self) -> Result<()> {
///         // Check that the interpreter/compiler exists and is runnable.
///         Ok(())
///     }
///
///     fn execute(&self, payload: &ExecutionPayload) -> Result<ExecutionOutcome> {
///         // Materialize payload input, spawn the toolchain, capture stdout and stderr,
///         // and return the process exit code and elapsed time.
///         # let _ = payload;
///         # unimplemented!()
///     }
/// }
/// ```
pub trait LanguageEngine {
    fn id(&self) -> &'static str;
    fn display_name(&self) -> &'static str {
        self.id()
    }
    fn aliases(&self) -> &[&'static str] {
        &[]
    }
    fn supports_sessions(&self) -> bool {
        false
    }
    fn validate(&self) -> Result<()> {
        Ok(())
    }
    fn toolchain_version(&self) -> Result<Option<String>> {
        Ok(None)
    }
    fn execute(&self, payload: &ExecutionPayload) -> Result<ExecutionOutcome>;
    fn start_session(&self) -> Result<Box<dyn LanguageSession>> {
        bail!("{} does not support interactive sessions yet", self.id())
    }
}

pub(crate) fn version_line_from_output(output: &Output) -> Option<String> {
    let stdout = String::from_utf8_lossy(&output.stdout);
    for line in stdout.lines() {
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    for line in stderr.lines() {
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    None
}

pub(crate) fn run_version_command(mut cmd: Command, context: &str) -> Result<Option<String>> {
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let output = cmd
        .output()
        .with_context(|| format!("failed to invoke {context}"))?;
    let version = version_line_from_output(&output);
    if output.status.success() || version.is_some() {
        Ok(version)
    } else {
        bail!("{context} exited with status {}", output.status);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecutionPayload {
    Inline {
        code: String,
        args: Vec<String>,
    },
    File {
        path: std::path::PathBuf,
        args: Vec<String>,
    },
    Stdin {
        code: String,
        args: Vec<String>,
    },
}

impl ExecutionPayload {
    pub fn from_input_source(source: &InputSource, args: &[String]) -> Result<Self> {
        let args = args.to_vec();
        match source {
            InputSource::Inline(code) => Ok(Self::Inline {
                code: normalize_inline_code(code).into_owned(),
                args,
            }),
            InputSource::File(path) => Ok(Self::File {
                path: path.clone(),
                args,
            }),
            InputSource::Stdin => {
                let mut buffer = String::new();
                std::io::stdin().read_to_string(&mut buffer)?;
                Ok(Self::Stdin { code: buffer, args })
            }
        }
    }

    pub fn as_inline(&self) -> Option<&str> {
        match self {
            ExecutionPayload::Inline { code, .. } => Some(code.as_str()),
            ExecutionPayload::Stdin { code, .. } => Some(code.as_str()),
            ExecutionPayload::File { .. } => None,
        }
    }

    pub fn as_file_path(&self) -> Option<&Path> {
        match self {
            ExecutionPayload::File { path, .. } => Some(path.as_path()),
            _ => None,
        }
    }

    pub fn args(&self) -> &[String] {
        match self {
            ExecutionPayload::Inline { args, .. } => args.as_slice(),
            ExecutionPayload::File { args, .. } => args.as_slice(),
            ExecutionPayload::Stdin { args, .. } => args.as_slice(),
        }
    }
}

fn normalize_inline_code(code: &str) -> Cow<'_, str> {
    if !code.contains('\\') {
        return Cow::Borrowed(code);
    }

    let mut result = String::with_capacity(code.len());
    let mut chars = code.chars().peekable();
    let mut in_single = false;
    let mut in_double = false;
    let mut escape_in_quote = false;

    while let Some(ch) = chars.next() {
        if in_single {
            result.push(ch);
            if escape_in_quote {
                escape_in_quote = false;
            } else if ch == '\\' {
                escape_in_quote = true;
            } else if ch == '\'' {
                in_single = false;
            }
            continue;
        }

        if in_double {
            result.push(ch);
            if escape_in_quote {
                escape_in_quote = false;
            } else if ch == '\\' {
                escape_in_quote = true;
            } else if ch == '"' {
                in_double = false;
            }
            continue;
        }

        match ch {
            '\'' => {
                in_single = true;
                result.push(ch);
            }
            '"' => {
                in_double = true;
                result.push(ch);
            }
            '\\' => match chars.next() {
                Some('n') => result.push('\n'),
                Some('r') => result.push('\r'),
                Some('t') => result.push('\t'),
                Some('\\') => result.push('\\'),
                Some(other) => {
                    result.push('\\');
                    result.push(other);
                }
                None => result.push('\\'),
            },
            _ => result.push(ch),
        }
    }

    Cow::Owned(result)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionOutcome {
    pub language: String,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub duration: Duration,
}

impl ExecutionOutcome {
    pub fn success(&self) -> bool {
        match self.exit_code {
            Some(code) => code == 0,
            None => self.stderr.trim().is_empty(),
        }
    }
}

pub struct LanguageRegistry {
    engines: HashMap<String, Box<dyn LanguageEngine + Send + Sync>>, // keyed by canonical id
    alias_lookup: HashMap<String, String>,
}

impl LanguageRegistry {
    pub fn bootstrap() -> Self {
        let mut registry = Self {
            engines: HashMap::new(),
            alias_lookup: HashMap::new(),
        };

        registry.register_language(PythonEngine::new());
        registry.register_language(BashEngine::new());
        registry.register_language(JavascriptEngine::new());
        registry.register_language(RubyEngine::new());
        registry.register_language(RustEngine::new());
        registry.register_language(GoEngine::new());
        registry.register_language(CSharpEngine::new());
        registry.register_language(TypeScriptEngine::new());
        registry.register_language(LuaEngine::new());
        registry.register_language(JavaEngine::new());
        registry.register_language(GroovyEngine::new());
        registry.register_language(PhpEngine::new());
        registry.register_language(KotlinEngine::new());
        registry.register_language(CEngine::new());
        registry.register_language(CppEngine::new());
        registry.register_language(REngine::new());
        registry.register_language(DartEngine::new());
        registry.register_language(SwiftEngine::new());
        registry.register_language(PerlEngine::new());
        registry.register_language(JuliaEngine::new());
        registry.register_language(HaskellEngine::new());
        registry.register_language(ElixirEngine::new());
        registry.register_language(CrystalEngine::new());
        registry.register_language(ZigEngine::new());
        registry.register_language(NimEngine::new());
        registry.apply_custom_aliases(&crate::aliases::load_custom_aliases());

        registry
    }

    /// Merge user-defined aliases from `aliases.toml` into the lookup table.
    pub fn apply_custom_aliases(&mut self, custom: &std::collections::BTreeMap<String, String>) {
        for (alias, lang) in custom {
            if self.engines.contains_key(lang) {
                self.alias_lookup.insert(alias.clone(), lang.clone());
            }
        }
    }

    pub fn register_language<E>(&mut self, engine: E)
    where
        E: LanguageEngine + Send + Sync + 'static,
    {
        let id = engine.id().to_string();
        for alias in engine.aliases() {
            self.alias_lookup
                .insert(canonical_language_id(alias), id.clone());
        }
        self.alias_lookup
            .insert(canonical_language_id(&id), id.clone());
        self.engines.insert(id, Box::new(engine));
    }

    pub fn resolve(&self, spec: &LanguageSpec) -> Option<&(dyn LanguageEngine + Send + Sync)> {
        let canonical = canonical_language_id(spec.canonical_id());
        let target_id = self
            .alias_lookup
            .get(&canonical)
            .cloned()
            .unwrap_or(canonical);
        self.engines
            .get(&target_id)
            .map(|engine| engine.as_ref() as _)
    }

    pub fn resolve_by_id(&self, id: &str) -> Option<&(dyn LanguageEngine + Send + Sync)> {
        let canonical = canonical_language_id(id);
        let target_id = self
            .alias_lookup
            .get(&canonical)
            .cloned()
            .unwrap_or(canonical);
        self.engines
            .get(&target_id)
            .map(|engine| engine.as_ref() as _)
    }

    pub fn engines(&self) -> impl Iterator<Item = &(dyn LanguageEngine + Send + Sync)> {
        self.engines.values().map(|engine| engine.as_ref() as _)
    }

    pub fn known_languages(&self) -> Vec<String> {
        let mut ids: Vec<_> = self.engines.keys().cloned().collect();
        ids.sort();
        ids
    }
}

/// Returns the package install command for a language, if one exists.
/// Returns (binary, args_before_package) so the caller can append the package name.
pub fn package_install_command(
    language_id: &str,
) -> Option<(&'static str, &'static [&'static str])> {
    match language_id {
        "python" => Some(("pip", &["install"])),
        "javascript" | "typescript" => Some(("npm", &["install"])),
        "rust" => Some(("cargo", &["add"])),
        "go" => Some(("go", &["get"])),
        "ruby" => Some(("gem", &["install"])),
        "php" => Some(("composer", &["require"])),
        "lua" => Some(("luarocks", &["install"])),
        "dart" => Some(("dart", &["pub", "add"])),
        "perl" => Some(("cpanm", &[])),
        "julia" => Some(("julia", &["-e"])), // special: wraps in Pkg.add()
        "haskell" => Some(("cabal", &["install"])),
        "nim" => Some(("nimble", &["install"])),
        "r" => Some(("Rscript", &["-e"])), // special: wraps in install.packages()
        "kotlin" => None,                  // no standard CLI package manager
        "java" => None,                    // maven/gradle are project-based
        "c" | "cpp" => None,               // system packages
        "bash" => None,
        "swift" => None,
        "crystal" => Some(("shards", &["install"])),
        "elixir" => None, // mix deps.get is project-based
        "groovy" => None,
        "csharp" => Some(("dotnet", &["add", "package"])),
        "zig" => None,
        _ => None,
    }
}

fn install_override_command(language_id: &str, package: &str) -> Option<std::process::Command> {
    let key = format!("RUN_INSTALL_COMMAND_{}", language_id.to_ascii_uppercase());
    let template = std::env::var(&key).ok()?;
    let expanded = if template.contains("{package}") {
        template.replace("{package}", package)
    } else {
        format!("{template} {package}")
    };
    let parts = shell_words::split(&expanded).ok()?;
    if parts.is_empty() {
        return None;
    }
    let mut cmd = std::process::Command::new(&parts[0]);
    for arg in &parts[1..] {
        cmd.arg(arg);
    }
    Some(cmd)
}

/// Build a full install command for a package in the given language.
/// Returns None if the language has no package manager.
pub fn build_install_command(language_id: &str, package: &str) -> Option<std::process::Command> {
    if let Some(cmd) = install_override_command(language_id, package) {
        return Some(cmd);
    }

    if language_id == "python" {
        let python = python::resolve_python_binary();
        let mut cmd = std::process::Command::new(python);
        cmd.arg("-m").arg("pip").arg("install").arg(package);
        return Some(cmd);
    }

    let (binary, base_args) = package_install_command(language_id)?;

    let mut cmd = std::process::Command::new(binary);

    match language_id {
        "julia" => {
            // julia -e 'using Pkg; Pkg.add("package")'
            cmd.arg("-e")
                .arg(format!("using Pkg; Pkg.add(\"{package}\")"));
        }
        "r" => {
            // Rscript -e 'install.packages("package", repos="https://cran.r-project.org")'
            cmd.arg("-e").arg(format!(
                "install.packages(\"{package}\", repos=\"https://cran.r-project.org\")"
            ));
        }
        _ => {
            for arg in base_args {
                cmd.arg(arg);
            }
            cmd.arg(package);
        }
    }

    Some(cmd)
}

pub fn default_language() -> &'static str {
    "python"
}

pub fn ensure_known_language(spec: &LanguageSpec, registry: &LanguageRegistry) -> Result<()> {
    if registry.resolve(spec).is_some() {
        return Ok(());
    }

    let available = registry.known_languages();
    bail!(
        "Unknown language '{}'. Available languages: {}",
        spec.canonical_id(),
        available.join(", ")
    )
}

pub fn detect_language_for_source(
    source: &ExecutionPayload,
    registry: &LanguageRegistry,
) -> Option<LanguageSpec> {
    if let Some(path) = source.as_file_path()
        && let Some(ext) = path.extension().and_then(|e| e.to_str())
    {
        let ext_lower = ext.to_ascii_lowercase();
        if let Some(lang) = language_from_extension(&ext_lower) {
            let spec = LanguageSpec::new(lang);
            if registry.resolve(&spec).is_some() {
                return Some(spec);
            }
        }
    }

    if let Some(code) = source.as_inline()
        && let Some(lang) = crate::detect::detect_language_from_snippet(code)
    {
        let spec = LanguageSpec::new(lang);
        if registry.resolve(&spec).is_some() {
            return Some(spec);
        }
    }

    None
}

/// Map a file extension (without dot) to a canonical language id.
pub fn language_from_extension(ext: &str) -> Option<&'static str> {
    match ext {
        "py" | "pyw" => Some("python"),
        "rs" => Some("rust"),
        "go" => Some("go"),
        "cs" => Some("csharp"),
        "ts" | "tsx" => Some("typescript"),
        "js" | "mjs" | "cjs" | "jsx" => Some("javascript"),
        "rb" => Some("ruby"),
        "lua" => Some("lua"),
        "java" => Some("java"),
        "groovy" => Some("groovy"),
        "php" => Some("php"),
        "kt" | "kts" => Some("kotlin"),
        "c" => Some("c"),
        "cpp" | "cc" | "cxx" | "hpp" | "hxx" => Some("cpp"),
        "sh" | "bash" | "zsh" => Some("bash"),
        "r" => Some("r"),
        "dart" => Some("dart"),
        "swift" => Some("swift"),
        "perl" | "pl" | "pm" => Some("perl"),
        "julia" | "jl" => Some("julia"),
        "hs" => Some("haskell"),
        "ex" | "exs" => Some("elixir"),
        "cr" => Some("crystal"),
        "zig" => Some("zig"),
        "nim" => Some("nim"),
        _ => None,
    }
}
