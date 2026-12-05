//! Pinned fetches: a file at a fixed URL lands under a destination directory only when its
//! SHA-256 is the recorded one.
//!
//! [`fetch_verified`] streams the body into a temporary file inside the destination directory,
//! hashing as it writes, and renames it into place only on a match; on any failure the
//! temporary file is removed, so a refused fetch leaves the directory as it found it.
//! [`Transport`] is the seam the tests fill with bytes they hold; [`ReqwestTransport`] is the
//! production transport.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use sha2::{Digest, Sha256};

/// Streams the body of a `GET`.
pub trait Transport {
    /// Writes the body of a successful `GET` of `url` into `sink`, or says why it cannot.
    fn get(&self, url: &str, sink: &mut dyn Write) -> Result<(), String>;
}

/// Async `reqwest` on its own current-thread `tokio` runtime, streaming the body by chunk.
pub struct ReqwestTransport {
    http: reqwest::Client,
    runtime: tokio::runtime::Runtime,
}

impl ReqwestTransport {
    /// A transport with a connect and a per-read timeout, but no limit on the whole body.
    pub fn new() -> Result<Self, String> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| format!("cannot start the HTTP runtime: {e}"))?;
        let http = reqwest::Client::builder()
            .user_agent("mintswarm-xtask")
            .connect_timeout(Duration::from_secs(30))
            .read_timeout(Duration::from_secs(60))
            .build()
            .map_err(|e| format!("cannot build the HTTP client: {e}"))?;
        Ok(ReqwestTransport { http, runtime })
    }
}

impl Transport for ReqwestTransport {
    fn get(&self, url: &str, sink: &mut dyn Write) -> Result<(), String> {
        self.runtime.block_on(async {
            let mut response = self
                .http
                .get(url)
                .send()
                .await
                .and_then(reqwest::Response::error_for_status)
                .map_err(|e| format!("GET {url}: {e}"))?;
            while let Some(chunk) = response
                .chunk()
                .await
                .map_err(|e| format!("GET {url}: {e}"))?
            {
                sink.write_all(&chunk)
                    .map_err(|e| format!("GET {url}: cannot write the body: {e}"))?;
            }
            Ok(())
        })
    }
}

/// The body of a `GET` of `url`, held in memory.
pub fn get_bytes(transport: &dyn Transport, url: &str) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    transport.get(url, &mut body)?;
    Ok(body)
}

/// Whether `hash` is a SHA-256 written as 64 lowercase hex characters.
pub fn is_sha256(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The SHA-256 of the file at `path`, as lowercase hex.
pub fn file_sha256(path: &Path) -> io::Result<String> {
    let mut sink = Hashing {
        inner: io::sink(),
        hasher: Sha256::new(),
    };
    io::copy(&mut fs::File::open(path)?, &mut sink)?;
    Ok(hex(&sink.hasher.finalize()))
}

/// `bytes` as lowercase hex.
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Fetches `url` into `dest_dir/name` when its SHA-256 is `sha256`, and returns the path.
/// Refuses an empty or malformed recorded hash before any request.
pub fn fetch_verified(
    transport: &dyn Transport,
    url: &str,
    sha256: &str,
    dest_dir: &Path,
    name: &str,
) -> Result<PathBuf, String> {
    if sha256.is_empty() {
        return Err(format!("{url}: no SHA-256 is recorded for it"));
    }
    if !is_sha256(sha256) {
        return Err(format!(
            "{url}: the recorded SHA-256 {sha256:?} is not 64 lowercase hex characters"
        ));
    }
    download(transport, url, Some(sha256), dest_dir, name).map(|(path, _)| path)
}

/// Fetches `url` into `dest_dir/name` whatever its hash, and returns the path and the SHA-256;
/// only a run that records first hashes uses it.
pub fn fetch_recording(
    transport: &dyn Transport,
    url: &str,
    dest_dir: &Path,
    name: &str,
) -> Result<(PathBuf, String), String> {
    download(transport, url, None, dest_dir, name)
}

/// Streams `url` into a temporary file in `dest_dir`, then renames it to `name` when the hash is
/// `expected` (or always, without one); the temporary file never outlives a failure.
fn download(
    transport: &dyn Transport,
    url: &str,
    expected: Option<&str>,
    dest_dir: &Path,
    name: &str,
) -> Result<(PathBuf, String), String> {
    fs::create_dir_all(dest_dir)
        .map_err(|e| format!("cannot create {}: {e}", dest_dir.display()))?;
    let temp = dest_dir.join(format!(".{name}.part-{}", std::process::id()));
    let result = stream_into(transport, url, &temp).and_then(|actual| match expected {
        Some(expected) if expected != actual => Err(format!(
            "{url}: SHA-256 {actual} differs from the recorded {expected}"
        )),
        _ => {
            let path = dest_dir.join(name);
            fs::rename(&temp, &path)
                .map_err(|e| format!("cannot move the download to {}: {e}", path.display()))?;
            Ok((path, actual))
        }
    });
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

/// Writes the body of `url` into a new file at `path`, and returns its SHA-256.
fn stream_into(transport: &dyn Transport, url: &str, path: &Path) -> Result<String, String> {
    let file =
        fs::File::create_new(path).map_err(|e| format!("cannot create {}: {e}", path.display()))?;
    let mut sink = Hashing {
        inner: io::BufWriter::new(file),
        hasher: Sha256::new(),
    };
    transport.get(url, &mut sink)?;
    sink.inner
        .flush()
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    Ok(hex(&sink.hasher.finalize()))
}

/// A writer that hashes what it passes on.
struct Hashing<W> {
    inner: W,
    hasher: Sha256,
}

impl<W: Write> Write for Hashing<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let written = self.inner.write(buf)?;
        self.hasher.update(&buf[..written]);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// A transport serving fixed bodies by URL and counting its requests, for the fetchers' tests.
#[cfg(test)]
pub mod fake {
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::io::Write;

    use super::Transport;

    /// Serves the bodies it holds; any other URL is an error.
    #[derive(Default)]
    pub struct FakeTransport {
        bodies: BTreeMap<String, Vec<u8>>,
        pub requests: RefCell<Vec<String>>,
    }

    impl FakeTransport {
        /// A transport serving `bodies`, keyed by URL.
        pub fn new(bodies: &[(&str, &[u8])]) -> Self {
            FakeTransport {
                bodies: bodies
                    .iter()
                    .map(|(url, body)| ((*url).to_owned(), body.to_vec()))
                    .collect(),
                requests: RefCell::default(),
            }
        }
    }

    impl Transport for FakeTransport {
        fn get(&self, url: &str, sink: &mut dyn Write) -> Result<(), String> {
            self.requests.borrow_mut().push(url.to_owned());
            let body = self
                .bodies
                .get(url)
                .ok_or_else(|| format!("GET {url}: 404"))?;
            // Two writes, so a body arrives in more than one chunk.
            let (head, tail) = body.split_at(body.len() / 2);
            sink.write_all(head).map_err(|e| e.to_string())?;
            sink.write_all(tail).map_err(|e| e.to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::FakeTransport;
    use super::*;

    const URL: &str = "https://example.test/a.bin";

    fn sha(bytes: &[u8]) -> String {
        hex(&Sha256::digest(bytes))
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .map(|entries| {
                entries
                    .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }

    #[test]
    fn a_matching_body_lands_under_its_name() {
        let scratch = tempfile::tempdir().unwrap();
        let dest = scratch.path().join("d");
        let transport = FakeTransport::new(&[(URL, b"payload")]);
        let path = fetch_verified(&transport, URL, &sha(b"payload"), &dest, "a.bin").unwrap();
        assert_eq!(path, dest.join("a.bin"));
        assert_eq!(fs::read(&path).unwrap(), b"payload");
        assert_eq!(names(&dest), ["a.bin"]);
    }

    #[test]
    fn a_mismatch_is_refused_and_leaves_nothing() {
        let scratch = tempfile::tempdir().unwrap();
        let transport = FakeTransport::new(&[(URL, b"tampered")]);
        let error =
            fetch_verified(&transport, URL, &sha(b"payload"), scratch.path(), "a.bin").unwrap_err();
        assert!(error.contains(&sha(b"tampered")), "{error}");
        assert!(error.contains(&sha(b"payload")), "{error}");
        assert!(names(scratch.path()).is_empty());
    }

    #[test]
    fn an_empty_or_malformed_hash_is_refused_before_any_request() {
        let scratch = tempfile::tempdir().unwrap();
        let transport = FakeTransport::new(&[(URL, b"payload")]);
        for hash in ["", "ABC", &sha(b"payload").to_uppercase()] {
            assert!(fetch_verified(&transport, URL, hash, scratch.path(), "a.bin").is_err());
        }
        assert!(transport.requests.borrow().is_empty());
        assert!(names(scratch.path()).is_empty());
    }

    #[test]
    fn a_failed_request_leaves_nothing() {
        let scratch = tempfile::tempdir().unwrap();
        let transport = FakeTransport::new(&[]);
        assert!(
            fetch_verified(&transport, URL, &sha(b"payload"), scratch.path(), "a.bin").is_err()
        );
        assert!(names(scratch.path()).is_empty());
    }

    #[test]
    fn recording_returns_the_hash() {
        let scratch = tempfile::tempdir().unwrap();
        let transport = FakeTransport::new(&[(URL, b"payload")]);
        let (path, hash) = fetch_recording(&transport, URL, scratch.path(), "a.bin").unwrap();
        assert_eq!(hash, sha(b"payload"));
        assert_eq!(file_sha256(&path).unwrap(), hash);
    }
}
