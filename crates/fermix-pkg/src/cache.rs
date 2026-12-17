//! Global content-addressed build cache with automatic LRU eviction (ADR-08).
//!
//! Eliminates per-workspace `target/` bloat by storing compiled artifacts and
//! static runtime archives in a single user-level cache directory keyed by
//! SHA-256 of canonical build inputs.

use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use fermix_abi::sha256_hex;

/// Default maximum cache size in bytes (512 MiB).
pub const DEFAULT_CACHE_MAX_BYTES: u64 = 512 * 1024 * 1024;

/// Cache format schema tag included in every key so incompatible layouts never collide.
const CACHE_SCHEMA_VERSION: &str = "fermix-cache-v1";

/// Canonical inputs hashed into a content-addressed artifact key.
#[derive(Debug, Clone)]
pub struct CacheKeyInput<'a> {
    pub compiler_version: &'a str,
    pub backend: &'a str,
    pub release: bool,
    pub shared_lib: bool,
    pub test_mode: bool,
    pub link_std: bool,
    pub link_libs: &'a [String],
    pub link_search: &'a [PathBuf],
    pub generated_source: &'a str,
}

/// Snapshot of cache directory usage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheStats {
    pub root: PathBuf,
    pub entry_count: usize,
    pub total_bytes: u64,
    pub max_bytes: u64,
}

/// Summary returned by an LRU garbage-collection pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheGcReport {
    pub evicted_entries: usize,
    pub reclaimed_bytes: u64,
    pub remaining_entries: usize,
    pub remaining_bytes: u64,
}

/// Global content-addressed build cache with bounded LRU storage.
#[derive(Debug, Clone)]
pub struct BuildCache {
    root: PathBuf,
    max_bytes: u64,
}

impl BuildCache {
    /// Opens (or prepares) the default global Fermix cache directory.
    ///
    /// Resolution order:
    /// 1. `FERMIX_CACHE_DIR`
    /// 2. Windows: `%LOCALAPPDATA%\fermix\cache` (fallback `%TEMP%\fermix-cache`)
    /// 3. Unix: `$XDG_CACHE_HOME/fermix` (fallback `$HOME/.cache/fermix`, fallback `/tmp/fermix-cache`)
    ///
    /// Maximum size defaults to 512 MiB and can be overridden via `FERMIX_CACHE_MAX_MB`.
    pub fn open_default() -> Self {
        let root = resolve_default_cache_dir();
        let max_bytes = env::var("FERMIX_CACHE_MAX_MB")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .map(|mb| mb.saturating_mul(1024 * 1024))
            .unwrap_or(DEFAULT_CACHE_MAX_BYTES);
        Self { root, max_bytes }
    }

    /// Creates a cache instance rooted at a specific directory and byte budget.
    pub fn with_root(root: impl Into<PathBuf>, max_bytes: u64) -> Self {
        Self {
            root: root.into(),
            max_bytes,
        }
    }

    /// Returns the root directory of this cache.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Returns the configured byte budget for automatic LRU eviction.
    pub fn max_bytes(&self) -> u64 {
        self.max_bytes
    }

    /// Computes a deterministic 64-char SHA-256 hex cache key from canonical build inputs.
    pub fn compute_key(input: &CacheKeyInput<'_>) -> String {
        let mut payload = String::with_capacity(input.generated_source.len() + 256);
        payload.push_str(CACHE_SCHEMA_VERSION);
        payload.push('\0');
        payload.push_str(env::consts::OS);
        payload.push('-');
        payload.push_str(env::consts::ARCH);
        payload.push('\0');
        payload.push_str(input.compiler_version);
        payload.push('\0');
        payload.push_str(input.backend);
        payload.push('\0');
        payload.push_str(if input.release { "rel" } else { "dbg" });
        payload.push('\0');
        payload.push_str(if input.shared_lib { "lib" } else { "bin" });
        payload.push('\0');
        payload.push_str(if input.test_mode { "test" } else { "norm" });
        payload.push('\0');
        payload.push_str(if input.link_std { "std" } else { "nostd" });
        payload.push('\0');
        for lib in input.link_libs {
            payload.push_str(lib);
            payload.push(',');
        }
        payload.push('\0');
        for dir in input.link_search {
            payload.push_str(&dir.to_string_lossy());
            payload.push(',');
        }
        payload.push('\0');
        payload.push_str(input.generated_source);
        sha256_hex(payload.as_bytes())
    }

    /// Returns the shared directory path for the cached `fermix-std` static runtime.
    pub fn runtime_dir(&self, runtime_tag: &str) -> PathBuf {
        let key = sha256_hex(
            format!(
                "{CACHE_SCHEMA_VERSION}\0{}\0{}\0{runtime_tag}",
                env::consts::OS,
                env::consts::ARCH
            )
            .as_bytes(),
        );
        self.root.join("runtime").join(&key[..16])
    }

    /// Resolves the storage path for an artifact key and extension.
    pub fn artifact_path(&self, key: &str, ext: &str) -> PathBuf {
        let shard = if key.len() >= 2 { &key[..2] } else { "00" };
        let file_name = if ext.is_empty() {
            key.to_string()
        } else {
            format!("{key}.{ext}")
        };
        self.root.join("artifacts").join(shard).join(file_name)
    }

    /// Looks up a cached artifact by key and touches its LRU stamp on hit.
    pub fn get(&self, key: &str, ext: &str) -> Option<PathBuf> {
        let path = self.artifact_path(key, ext);
        if path.is_file() {
            touch_lru_stamp(&path);
            Some(path)
        } else {
            None
        }
    }

    /// Copies a freshly compiled artifact into the cache atomically and enforces the LRU budget.
    pub fn put(&self, key: &str, ext: &str, source_artifact: &Path) -> io::Result<PathBuf> {
        let dest = self.artifact_path(key, ext);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let tmp = dest.with_extension(format!("tmp.{}.{nonce}", std::process::id()));
        fs::copy(source_artifact, &tmp)?;
        if let Err(err) = fs::rename(&tmp, &dest) {
            // On Windows, renaming over an existing file can fail; replace cleanly.
            let _ = fs::remove_file(&dest);
            if fs::rename(&tmp, &dest).is_err() {
                let _ = fs::remove_file(&tmp);
                return Err(err);
            }
        }
        touch_lru_stamp(&dest);
        let _ = self.gc(self.max_bytes);
        Ok(dest)
    }

    /// Computes current cache statistics across `artifacts/` and `runtime/`.
    pub fn stats(&self) -> io::Result<CacheStats> {
        let entries = collect_cache_files(&self.root)?;
        let total_bytes = entries.iter().map(|e| e.size).sum();
        Ok(CacheStats {
            root: self.root.clone(),
            entry_count: entries.len(),
            total_bytes,
            max_bytes: self.max_bytes,
        })
    }

    /// Evicts least-recently-used cached artifacts until total size is at most `target_max_bytes`.
    pub fn gc(&self, target_max_bytes: u64) -> io::Result<CacheGcReport> {
        let mut entries = collect_cache_files(&self.root)?;
        let mut total_bytes: u64 = entries.iter().map(|e| e.size).sum();
        if total_bytes <= target_max_bytes {
            return Ok(CacheGcReport {
                evicted_entries: 0,
                reclaimed_bytes: 0,
                remaining_entries: entries.len(),
                remaining_bytes: total_bytes,
            });
        }

        // Oldest LRU timestamp first.
        entries.sort_by_key(|e| e.lru_nanos);

        let mut evicted_entries = 0usize;
        let mut reclaimed_bytes = 0u64;
        for entry in &entries {
            if total_bytes <= target_max_bytes {
                break;
            }
            if fs::remove_file(&entry.path).is_ok() {
                let _ = fs::remove_file(stamp_path_for(&entry.path));
                total_bytes = total_bytes.saturating_sub(entry.size);
                reclaimed_bytes = reclaimed_bytes.saturating_add(entry.size);
                evicted_entries += 1;
            }
        }

        Ok(CacheGcReport {
            evicted_entries,
            reclaimed_bytes,
            remaining_entries: entries.len().saturating_sub(evicted_entries),
            remaining_bytes: total_bytes,
        })
    }

    /// Removes all cached artifacts and runtime files under the cache root.
    pub fn clean(&self) -> io::Result<CacheGcReport> {
        let before = self.stats()?;
        for sub in ["artifacts", "runtime"] {
            let dir = self.root.join(sub);
            if dir.exists() {
                fs::remove_dir_all(&dir)?;
            }
        }
        Ok(CacheGcReport {
            evicted_entries: before.entry_count,
            reclaimed_bytes: before.total_bytes,
            remaining_entries: 0,
            remaining_bytes: 0,
        })
    }
}

/// Returns the platform-appropriate file extension for cached build outputs.
pub fn platform_artifact_ext(shared_lib: bool) -> &'static str {
    if shared_lib {
        if cfg!(target_os = "windows") {
            "dll"
        } else if cfg!(target_os = "macos") {
            "dylib"
        } else {
            "so"
        }
    } else if cfg!(target_os = "windows") {
        "exe"
    } else {
        "bin"
    }
}

struct CacheEntry {
    path: PathBuf,
    size: u64,
    lru_nanos: u128,
}

fn stamp_path_for(artifact: &Path) -> PathBuf {
    let mut os = artifact.as_os_str().to_os_string();
    os.push(".lru");
    PathBuf::from(os)
}

fn touch_lru_stamp(artifact: &Path) {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let _ = fs::write(stamp_path_for(artifact), nanos.to_string());
}

fn read_lru_nanos(artifact: &Path, meta: &fs::Metadata) -> u128 {
    if let Ok(raw) = fs::read_to_string(stamp_path_for(artifact))
        && let Ok(parsed) = raw.trim().parse::<u128>()
    {
        return parsed;
    }
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

fn collect_cache_files(root: &Path) -> io::Result<Vec<CacheEntry>> {
    let mut out = Vec::new();
    for sub in ["artifacts", "runtime"] {
        let dir = root.join(sub);
        if dir.exists() {
            walk_dir(&dir, &mut out)?;
        }
    }
    Ok(out)
}

fn walk_dir(dir: &Path, out: &mut Vec<CacheEntry>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            walk_dir(&path, out)?;
        } else if path.is_file() {
            if path.extension().and_then(|s| s.to_str()) == Some("lru") {
                continue;
            }
            if let Ok(meta) = entry.metadata() {
                let lru_nanos = read_lru_nanos(&path, &meta);
                out.push(CacheEntry {
                    path,
                    size: meta.len(),
                    lru_nanos,
                });
            }
        }
    }
    Ok(())
}

fn resolve_default_cache_dir() -> PathBuf {
    if let Ok(dir) = env::var("FERMIX_CACHE_DIR")
        && !dir.trim().is_empty()
    {
        return PathBuf::from(dir);
    }
    if cfg!(target_os = "windows") {
        if let Ok(local) = env::var("LOCALAPPDATA")
            && !local.trim().is_empty()
        {
            return PathBuf::from(local).join("fermix").join("cache");
        }
        return env::temp_dir().join("fermix-cache");
    }
    if let Ok(xdg) = env::var("XDG_CACHE_HOME")
        && !xdg.trim().is_empty()
    {
        return PathBuf::from(xdg).join("fermix");
    }
    if let Ok(home) = env::var("HOME")
        && !home.trim().is_empty()
    {
        return PathBuf::from(home).join(".cache").join("fermix");
    }
    env::temp_dir().join("fermix-cache")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_cache_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        env::temp_dir().join(format!(
            "fermix_cache_test_{tag}_{}_{nanos}",
            std::process::id()
        ))
    }

    #[test]
    fn key_is_deterministic_and_sensitive_to_inputs() {
        let base = CacheKeyInput {
            compiler_version: "0.2.0",
            backend: "c23",
            release: false,
            shared_lib: false,
            test_mode: false,
            link_std: false,
            link_libs: &[],
            link_search: &[],
            generated_source: "int main(void) { return 0; }",
        };
        let k1 = BuildCache::compute_key(&base);
        let k2 = BuildCache::compute_key(&base);
        assert_eq!(k1, k2);
        assert_eq!(k1.len(), 64);

        let mut rel = base.clone();
        rel.release = true;
        assert_ne!(k1, BuildCache::compute_key(&rel));

        let mut modified = base;
        modified.generated_source = "int main(void) { return 1; }";
        assert_ne!(k1, BuildCache::compute_key(&modified));
    }

    #[test]
    fn put_get_and_lru_eviction_work() {
        let root = temp_cache_dir("lru");
        let cache = BuildCache::with_root(&root, 200);
        let src_dir = temp_cache_dir("src");
        fs::create_dir_all(&src_dir).expect("create src dir");

        let f1 = src_dir.join("a.bin");
        let f2 = src_dir.join("b.bin");
        let f3 = src_dir.join("c.bin");
        fs::write(&f1, vec![b'a'; 80]).expect("write f1");
        fs::write(&f2, vec![b'b'; 80]).expect("write f2");
        fs::write(&f3, vec![b'c'; 80]).expect("write f3");

        let k1 = sha256_hex(b"entry-1");
        let k2 = sha256_hex(b"entry-2");
        let k3 = sha256_hex(b"entry-3");

        let p1 = cache.put(&k1, "bin", &f1).expect("put k1");
        // Pin deterministic LRU timestamps so k2 is oldest, k1 is newest.
        fs::write(stamp_path_for(&p1), "100").expect("stamp k1");
        let p2 = cache.put(&k2, "bin", &f2).expect("put k2");
        fs::write(stamp_path_for(&p2), "50").expect("stamp k2");

        // Putting k3 pushes total to 240 > 200, so oldest (k2) must be evicted.
        let p3 = cache.put(&k3, "bin", &f3).expect("put k3");
        assert!(p3.is_file());
        assert!(cache.get(&k1, "bin").is_some());
        assert!(cache.get(&k2, "bin").is_none());
        assert!(cache.get(&k3, "bin").is_some());

        let stats = cache.stats().expect("stats");
        assert_eq!(stats.entry_count, 2);
        assert_eq!(stats.total_bytes, 160);

        let cleaned = cache.clean().expect("clean");
        assert_eq!(cleaned.evicted_entries, 2);
        assert_eq!(cleaned.remaining_entries, 0);

        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&src_dir);
    }
}
