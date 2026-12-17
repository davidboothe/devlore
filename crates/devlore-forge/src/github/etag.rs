//! GitHub's ETag cache (issue #9, "GitHub rate limits"): a GET that has a
//! cached ETag for its URL sends `If-None-Match`, and a `304 Not Modified`
//! (which doesn't count against the rate limit) is answered from the cache.
//!
//! Entries live in memory for the life of the handle and, when a directory
//! is set ([`super::GitHubForge::with_etag_cache_dir`]), on disk so the next
//! process starts warm. Both are keyed by the token's SHA-256 and the full
//! URL: GitHub's ETags vary by `Authorization`, so two tokens never share an
//! entry. The token itself is never stored: a file's name is the SHA-256 of
//! the key, and it holds the URL, the ETag, the headers devlore reads
//! (`etag`, `link`, `content-type`) and the body.
//!
//! The disk cache is best effort: a file that can't be read or written is
//! skipped, never an error.

use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::http::{Response, hex};

/// The response headers kept with a cached body.
const KEPT_HEADERS: [&str; 3] = ["etag", "link", "content-type"];

/// One cached response: what a 304 stands for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Cached {
    /// The full request URL, checked on load.
    pub url: String,
    pub etag: String,
    /// Kept headers, names lowercased.
    pub headers: Vec<(String, String)>,
    /// The body as UTF-8 (GitHub's API answers JSON).
    pub body: String,
}

impl Cached {
    /// A cache entry for a 200 `response` to `url`, if it carries an ETag
    /// and a UTF-8 body.
    pub fn from_response(url: &str, response: &Response) -> Option<Self> {
        if response.status != 200 {
            return None;
        }
        let etag = response.header("etag")?.to_string();
        let body = String::from_utf8(response.body.clone()).ok()?;
        let headers = response
            .headers
            .iter()
            .filter(|(name, _)| KEPT_HEADERS.contains(&name.to_ascii_lowercase().as_str()))
            .map(|(name, value)| (name.to_ascii_lowercase(), value.clone()))
            .collect();
        Some(Cached {
            url: url.to_string(),
            etag,
            headers,
            body,
        })
    }

    /// The cached response, as a 200.
    pub fn to_response(&self) -> Response {
        Response {
            status: 200,
            headers: self.headers.clone(),
            body: self.body.clone().into_bytes(),
        }
    }
}

/// The in-memory cache plus the optional directory.
#[derive(Debug)]
pub(crate) struct EtagCache {
    /// SHA-256 of the token (or `anonymous`): the first half of every key.
    token_hash: String,
    memory: Mutex<HashMap<String, Cached>>,
    dir: Option<PathBuf>,
}

impl EtagCache {
    pub fn new(token_hash: String) -> Self {
        EtagCache {
            token_hash,
            memory: Mutex::new(HashMap::new()),
            dir: None,
        }
    }

    pub fn set_dir(&mut self, dir: PathBuf) {
        self.dir = Some(dir);
    }

    /// The cache key for `url`: token hash and URL.
    fn key(&self, url: &str) -> String {
        format!("{} {url}", self.token_hash)
    }

    /// The file holding `key`'s entry: `<dir>/<sha256(key)>.json`.
    fn file(&self, dir: &Path, key: &str) -> PathBuf {
        dir.join(format!("{}.json", hex(&Sha256::digest(key.as_bytes()))))
    }

    /// The entry for `url`, from memory or else from disk.
    pub fn get(&self, url: &str) -> Option<Cached> {
        let key = self.key(url);
        if let Some(hit) = self.lock().get(&key) {
            return Some(hit.clone());
        }
        let dir = self.dir.as_ref()?;
        let text = fs::read_to_string(self.file(dir, &key)).ok()?;
        let cached: Cached = serde_json::from_str(&text).ok()?;
        if cached.url != url {
            return None;
        }
        self.lock().insert(key, cached.clone());
        Some(cached)
    }

    /// Stores `entry` for `url` in memory and, if a directory is set, on
    /// disk.
    pub fn put(&self, url: &str, entry: Cached) {
        let key = self.key(url);
        if let Some(dir) = &self.dir {
            let _ = write_file(dir, &self.file(dir, &key), &entry);
        }
        self.lock().insert(key, entry);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Cached>> {
        self.memory.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Tells concurrent writers in one process apart: each write gets its own
/// temp file.
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// A temp file name next to `path` that no other write uses: the process
/// id, a per-process counter and the clock.
fn temp_path(path: &Path) -> PathBuf {
    let n = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    path.with_extension(format!("json.{}.{n}.{nanos}.tmp", std::process::id()))
}

/// Writes `entry` to `path` atomically (a temp file of its own, then a
/// rename), owner read/write only on Unix. The temp file is created with
/// `create_new`, so two writers never share one, and it is removed if the
/// write or the rename fails.
fn write_file(dir: &Path, path: &Path, entry: &Cached) -> std::io::Result<()> {
    create_dir(dir)?;
    let json = serde_json::to_vec(entry).map_err(std::io::Error::other)?;
    let tmp = temp_path(path);
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp)?;
    let written = file.write_all(&json).and_then(|()| file.sync_all());
    drop(file);
    written
        .and_then(|()| fs::rename(&tmp, path))
        .inspect_err(|_| {
            let _ = fs::remove_file(&tmp);
        })
}

fn create_dir(dir: &Path) -> std::io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(body: &str) -> Cached {
        Cached {
            url: "https://api.github.com/user".into(),
            etag: "\"e\"".into(),
            headers: Vec::new(),
            body: body.into(),
        }
    }

    fn temp_files(dir: &Path) -> Vec<PathBuf> {
        fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.to_string_lossy().ends_with(".tmp"))
            .collect()
    }

    #[test]
    fn every_write_gets_its_own_temp_file() {
        let path = Path::new("/x/abc.json");
        assert_ne!(temp_path(path), temp_path(path));
    }

    #[test]
    fn concurrent_writers_of_one_entry_leave_a_whole_file_and_no_temp_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("abc.json");
        let threads: Vec<_> = (0..16)
            .map(|i| {
                let dir = dir.path().to_path_buf();
                let path = path.clone();
                std::thread::spawn(move || {
                    for j in 0..20 {
                        // Bodies of different lengths: a shared temp file
                        // would interleave or truncate them.
                        let body = "x".repeat(1 + (i * 20 + j) % 97);
                        write_file(&dir, &path, &entry(&body)).unwrap();
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        let text = fs::read_to_string(&path).unwrap();
        let cached: Cached = serde_json::from_str(&text).unwrap();
        assert!(cached.body.chars().all(|c| c == 'x'));
        assert!(temp_files(dir.path()).is_empty());
    }

    #[test]
    fn a_failed_rename_removes_its_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        // The target is a non-empty directory: the rename fails.
        let path = dir.path().join("abc.json");
        fs::create_dir(&path).unwrap();
        fs::write(path.join("keep"), b"x").unwrap();
        assert!(write_file(dir.path(), &path, &entry("b")).is_err());
        assert!(temp_files(dir.path()).is_empty());
    }
}
