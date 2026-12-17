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

/// Writes `entry` to `path` atomically (a temp file, then a rename), owner
/// read/write only on Unix.
fn write_file(dir: &Path, path: &Path, entry: &Cached) -> std::io::Result<()> {
    create_dir(dir)?;
    let json = serde_json::to_vec(entry).map_err(std::io::Error::other)?;
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    {
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp)?;
        file.write_all(&json)?;
    }
    fs::rename(&tmp, path).inspect_err(|_| {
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
