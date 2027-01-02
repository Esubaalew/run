use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

const MAX_CACHE_BYTES: u64 = 500 * 1024 * 1024;
const MAX_CACHE_ENTRIES: usize = 200;

/// Summary information for the persistent build cache.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CacheStats {
    /// Number of indexed cache entries.
    pub entries: usize,
    /// Total bytes tracked by the cache index.
    pub total_bytes: u64,
    /// Entry count by language namespace.
    pub by_language: Vec<(String, usize)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CacheIndex {
    entries: HashMap<String, CacheIndexEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CacheIndexEntry {
    lang: String,
    path: PathBuf,
    size: u64,
    atime: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CacheMeta {
    lang: String,
    source_hash: u64,
    toolchain: String,
    created_at: u64,
    size: u64,
}

/// Return the root directory for run-kit cache data.
pub fn root_dir() -> PathBuf {
    if let Some(path) = std::env::var_os("RUN_CACHE_HOME").filter(|path| !path.is_empty()) {
        let path = PathBuf::from(path);
        return std::path::absolute(&path).unwrap_or(path).join("run-kit");
    }
    dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("run-kit")
}

/// Return cache statistics from the current index.
pub fn stats() -> Result<CacheStats> {
    stats_at(&root_dir())
}

fn stats_at(root: &Path) -> Result<CacheStats> {
    let mut lock = index_lock(root)?;
    let _guard = lock.write().context("failed to lock cache index")?;
    let index = read_index(root)?;
    let mut by_lang: HashMap<String, usize> = HashMap::new();
    let mut total = 0;
    for entry in index.entries.values() {
        *by_lang.entry(entry.lang.clone()).or_insert(0) += 1;
        total += entry.size;
    }
    let mut by_language = by_lang.into_iter().collect::<Vec<_>>();
    by_language.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(CacheStats {
        entries: index.entries.len(),
        total_bytes: total,
        by_language,
    })
}

/// Clear every persistent build cache entry.
pub fn clear() -> Result<()> {
    clear_at(&root_dir())
}

fn clear_at(root: &Path) -> Result<()> {
    let mut lock = index_lock(root)?;
    let _guard = lock.write().context("failed to lock cache index")?;
    if root.exists() {
        fs::remove_dir_all(root).with_context(|| format!("failed to remove {}", root.display()))?;
    }
    Ok(())
}

/// Clear entries belonging to a single language namespace.
pub fn clear_lang(lang: &str) -> Result<()> {
    clear_lang_at(&root_dir(), lang)
}

fn clear_lang_at(root: &Path, lang: &str) -> Result<()> {
    let mut lock = index_lock(root)?;
    let _guard = lock.write().context("failed to lock cache index")?;
    let mut index = read_index(root)?;
    let ids = index
        .entries
        .iter()
        .filter_map(|(id, entry)| (entry.lang == lang).then_some(id.clone()))
        .collect::<Vec<_>>();
    for id in ids {
        if let Some(entry) = index.entries.remove(&id) {
            let entry_dir = entry.path.parent().unwrap_or(entry.path.as_path());
            let _ = fs::remove_dir_all(entry_dir);
        }
    }
    write_index(root, &index)
}

/// Look up a cached binary path for a language namespace and source hash.
pub fn lookup(namespace: &str, source_hash: u64) -> Option<PathBuf> {
    lookup_at(&root_dir(), namespace, source_hash)
}

fn lookup_at(root: &Path, namespace: &str, source_hash: u64) -> Option<PathBuf> {
    let toolchain = toolchain_fingerprint(namespace);
    let id = entry_id(namespace, source_hash, &toolchain);
    let path = entry_path(root, namespace, &id);
    let mut lock = index_lock(root).ok()?;
    let _guard = lock.write().ok()?;
    if !path.exists() {
        return None;
    }

    if let Ok(mut index) = read_index(root) {
        let size = path.metadata().map(|m| m.len()).unwrap_or(0);
        index.entries.insert(
            id,
            CacheIndexEntry {
                lang: namespace.to_string(),
                path: path.clone(),
                size,
                atime: now_secs(),
            },
        );
        let _ = write_index(root, &index);
    }
    Some(path)
}

/// Store a compiled binary for a language namespace and source hash.
pub fn store(namespace: &str, source_hash: u64, binary: &Path) -> Option<PathBuf> {
    store_at(&root_dir(), namespace, source_hash, binary)
}

fn store_at(root: &Path, namespace: &str, source_hash: u64, binary: &Path) -> Option<PathBuf> {
    let toolchain = toolchain_fingerprint(namespace);
    let id = entry_id(namespace, source_hash, &toolchain);
    let path = entry_path(root, namespace, &id);
    let mut lock = index_lock(root).ok()?;
    let _guard = lock.write().ok()?;
    let entry_dir = path.parent()?;
    fs::create_dir_all(entry_dir).ok()?;
    // Publish the binary only after the copy is complete. A simultaneous
    // compiler of the same source can reuse the already published binary.
    if !path.exists() {
        let temp = tempfile::NamedTempFile::new_in(entry_dir).ok()?;
        fs::copy(binary, temp.path()).ok()?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o755)).ok()?;
        }
        temp.persist(&path).ok()?;
    }

    let size = path.metadata().map(|m| m.len()).unwrap_or(0);
    let meta = CacheMeta {
        lang: namespace.to_string(),
        source_hash,
        toolchain,
        created_at: now_secs(),
        size,
    };
    let meta_path = entry_dir.join("meta.json");
    if let Ok(text) = serde_json::to_string_pretty(&meta) {
        let _ = fs::write(meta_path, text);
    }

    if let Ok(mut index) = read_index(root) {
        index.entries.insert(
            id,
            CacheIndexEntry {
                lang: namespace.to_string(),
                path: path.clone(),
                size,
                atime: now_secs(),
            },
        );
        let _ = evict_if_needed(&mut index);
        let _ = write_index(root, &index);
    }

    Some(path)
}

/// Return an incremental workspace path managed by the build cache.
pub fn workspace(namespace: &str, source_hash: u64) -> Result<PathBuf> {
    let toolchain = toolchain_fingerprint(namespace);
    let id = entry_id(namespace, source_hash, &toolchain);
    let root = root_dir();
    let mut lock = index_lock(&root)?;
    let _guard = lock.write().context("failed to lock cache index")?;
    let dir = root
        .join("builds")
        .join(namespace)
        .join(id)
        .join("workspace");
    fs::create_dir_all(&dir).with_context(|| format!("failed to create {}", dir.display()))?;
    Ok(dir)
}

fn entry_id(namespace: &str, source_hash: u64, toolchain: &str) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"run-kit/v1");
    hasher.update(namespace.as_bytes());
    hasher.update(&source_hash.to_le_bytes());
    hasher.update(toolchain.as_bytes());
    let hash = hasher.finalize();
    hash.to_hex()[..16].to_string()
}

fn entry_path(root: &Path, namespace: &str, id: &str) -> PathBuf {
    let suffix = std::env::consts::EXE_SUFFIX;
    root.join("builds")
        .join(namespace)
        .join(id)
        .join(format!("bin{suffix}"))
}

// The lock lives beside the cache root, so clearing the root never removes
// the locked inode or creates a second, independent lock for other processes.
fn index_lock(root: &Path) -> Result<fd_lock::RwLock<File>> {
    let mut lock_name = root.as_os_str().to_os_string();
    lock_name.push(".lock");
    let path = PathBuf::from(lock_name);
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)?;
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .with_context(|| format!("failed to open {}", path.display()))?;
    Ok(fd_lock::RwLock::new(file))
}

// All callers hold the index lock. A malformed index from an older Run
// version can be reconstructed from published binaries without deleting them.
fn read_index(root: &Path) -> Result<CacheIndex> {
    let path = root.join("index.json");
    match fs::read(&path) {
        Ok(text) => match serde_json::from_slice(&text) {
            Ok(index) => Ok(index),
            Err(_) => {
                let recovered = rebuild_index(root)?;
                write_index(root, &recovered)?;
                Ok(recovered)
            }
        },
        Err(err) if err.kind() == io::ErrorKind::NotFound => rebuild_index(root),
        Err(err) => Err(err).with_context(|| format!("failed to read {}", path.display())),
    }
}

fn rebuild_index(root: &Path) -> Result<CacheIndex> {
    let mut index = CacheIndex {
        entries: HashMap::new(),
    };
    let builds = match fs::read_dir(root.join("builds")) {
        Ok(builds) => builds,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(index),
        Err(err) => return Err(err.into()),
    };
    for namespace in builds.flatten() {
        if !namespace.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let Ok(lang) = namespace.file_name().into_string() else {
            continue;
        };
        let Ok(entries) = fs::read_dir(namespace.path()) else {
            continue;
        };
        for entry in entries.flatten() {
            if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            let Ok(id) = entry.file_name().into_string() else {
                continue;
            };
            if id.len() != 16 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
                continue;
            }
            let path = entry_path(root, &lang, &id);
            let Ok(metadata) = path.symlink_metadata() else {
                continue;
            };
            if !metadata.is_file() {
                continue;
            }
            let atime = metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map(|duration| duration.as_secs())
                .unwrap_or(0);
            index.entries.insert(
                id,
                CacheIndexEntry {
                    lang: lang.clone(),
                    path,
                    size: metadata.len(),
                    atime,
                },
            );
        }
    }
    Ok(index)
}

fn write_index(root: &Path, index: &CacheIndex) -> Result<()> {
    let path = root.join("index.json");
    fs::create_dir_all(root)?;
    let mut temp = tempfile::NamedTempFile::new_in(root)?;
    serde_json::to_writer_pretty(&mut temp, index)?;
    temp.flush()?;
    temp.as_file().sync_all()?;
    temp.persist(&path)
        .with_context(|| format!("failed to write {}", path.display()))?;
    Ok(())
}

fn evict_if_needed(index: &mut CacheIndex) -> Result<()> {
    loop {
        let total = index.entries.values().map(|entry| entry.size).sum::<u64>();
        if total <= MAX_CACHE_BYTES && index.entries.len() <= MAX_CACHE_ENTRIES {
            break;
        }
        let Some((oldest_id, oldest)) = index
            .entries
            .iter()
            .min_by_key(|(_, entry)| entry.atime)
            .map(|(id, entry)| (id.clone(), entry.clone()))
        else {
            break;
        };
        index.entries.remove(&oldest_id);
        let entry_dir = oldest.path.parent().unwrap_or(oldest.path.as_path());
        let _ = fs::remove_dir_all(entry_dir);
    }
    Ok(())
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn toolchain_fingerprint(namespace: &str) -> String {
    let lang = namespace.split('-').next().unwrap_or(namespace);
    let candidates: &[(&str, &[&str])] = match lang {
        "rust" => &[("rustc", &["--version"])],
        "go" => &[("go", &["version"])],
        "c" => &[
            ("cc", &["--version"]),
            ("clang", &["--version"]),
            ("gcc", &["--version"]),
        ],
        "cpp" => &[
            ("c++", &["--version"]),
            ("clang++", &["--version"]),
            ("g++", &["--version"]),
        ],
        "java" => &[("java", &["-version"])],
        "kotlin" => &[("kotlinc", &["-version"])],
        "zig" => &[("zig", &["version"])],
        _ => &[],
    };

    for (program, args) in candidates {
        let resolved = which::which(program).unwrap_or_else(|_| PathBuf::from(program));
        if let Ok(output) = std::process::Command::new(resolved).args(*args).output() {
            let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
            text.push_str(&String::from_utf8_lossy(&output.stderr));
            let version = text.lines().next().unwrap_or("").trim();
            if !version.is_empty() {
                return version.to_string();
            }
        }
    }

    "unknown-toolchain".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    // Invoked in separate test-harness processes by the regression below.
    #[test]
    fn concurrent_cache_worker() {
        let Some(root) = std::env::var_os("RUN_TEST_CACHE_ROOT") else {
            return;
        };
        let root = PathBuf::from(root);
        let worker = std::env::var("RUN_TEST_CACHE_WORKER")
            .unwrap()
            .parse::<u64>()
            .unwrap();
        let binary = root.parent().unwrap().join("source.bin");
        for i in 0..12 {
            let hash = worker * 12 + i;
            let path = store_at(&root, "test", hash, &binary).unwrap();
            assert_eq!(fs::read(&path).unwrap(), b"complete binary");
            assert_eq!(lookup_at(&root, "test", hash), Some(path));
            assert!(stats_at(&root).unwrap().entries > 0);
        }
    }

    #[test]
    fn concurrent_processes_preserve_cache_index() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("run-kit");
        fs::write(temp.path().join("source.bin"), b"complete binary").unwrap();
        let mut children = Vec::new();
        for worker in 0..6 {
            children.push(
                std::process::Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "cache::tests::concurrent_cache_worker",
                        "--nocapture",
                    ])
                    .env("RUN_TEST_CACHE_ROOT", &root)
                    .env("RUN_TEST_CACHE_WORKER", worker.to_string())
                    .spawn()
                    .unwrap(),
            );
        }
        for mut child in children {
            assert!(child.wait().unwrap().success());
        }
        assert_eq!(stats_at(&root).unwrap().entries, 72);
        let index: CacheIndex =
            serde_json::from_slice(&fs::read(root.join("index.json")).unwrap()).unwrap();
        assert_eq!(index.entries.len(), 72);
        assert!(
            index
                .entries
                .values()
                .all(|entry| fs::read(&entry.path).unwrap() == b"complete binary")
        );
    }

    #[test]
    fn damaged_index_recovers_and_clear_preserves_lock() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("run-kit");
        let binary = temp.path().join("source.bin");
        fs::write(&binary, b"complete binary").unwrap();
        let a = store_at(&root, "test", 1, &binary).unwrap();
        let b = store_at(&root, "other", 2, &binary).unwrap();
        fs::write(root.join("index.json"), b"{broken").unwrap();
        assert_eq!(stats_at(&root).unwrap().entries, 2);
        assert!(
            serde_json::from_slice::<CacheIndex>(&fs::read(root.join("index.json")).unwrap())
                .is_ok()
        );
        assert_eq!(lookup_at(&root, "test", 1), Some(a.clone()));
        clear_lang_at(&root, "test").unwrap();
        assert!(!a.exists());
        assert!(b.exists());
        assert_eq!(stats_at(&root).unwrap().entries, 1);
        clear_at(&root).unwrap();
        assert!(!root.exists());
        assert!(temp.path().join("run-kit.lock").is_file());
        assert_eq!(stats_at(&root).unwrap().entries, 0);
        assert_eq!(fs::read(binary).unwrap(), b"complete binary");
    }

    #[test]
    fn entry_id_is_stable() {
        assert_eq!(
            entry_id("rust", 42, "rustc 1.0"),
            entry_id("rust", 42, "rustc 1.0")
        );
    }

    #[test]
    fn entry_id_changes_with_toolchain() {
        assert_ne!(
            entry_id("rust", 42, "rustc 1.0"),
            entry_id("rust", 42, "rustc 2.0")
        );
    }

    #[test]
    fn stats_empty_index_is_valid() {
        let index = CacheIndex {
            entries: HashMap::new(),
        };
        assert!(index.entries.is_empty());
    }
}
