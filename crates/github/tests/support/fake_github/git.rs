//! The fake's git host and bare repository: a root and leaf certificate generated with
//! `openssl`, a TLS listener, `git http-backend` behind a token check, and the `git` calls the
//! REST API makes on the bare repository.

use std::io;
use std::net::SocketAddr;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderName, HeaderValue, StatusCode, header};
use axum::response::Response;
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::crypto::ring;
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio_rustls::server::TlsStream;

use super::{BODY_LIMIT, Shared, auth, is_sha, refuse};

/// The longest a TLS handshake may take before the connection is dropped.
const HANDSHAKE: Duration = Duration::from_secs(10);

/// The id git gives a ref that does not exist yet, for a create-only `update-ref`.
const ZERO_ID: &str = "0000000000000000000000000000000000000000";

/// The `openssl` config of the generated certificates: the root's and the leaf's extensions.
const OPENSSL_CONFIG: &str = "\
[req]
distinguished_name = dn
prompt = no
[dn]
CN = mintswarm test
[root]
basicConstraints = critical, CA:TRUE
keyUsage = critical, keyCertSign, cRLSign
subjectKeyIdentifier = hash
[leaf]
basicConstraints = critical, CA:FALSE
keyUsage = critical, digitalSignature, keyEncipherment
extendedKeyUsage = serverAuth
subjectAltName = DNS:localhost, IP:127.0.0.1
subjectKeyIdentifier = hash
authorityKeyIdentifier = keyid
";

/// Generates, in `dir`, a root (`root.pem`, `root.key`) and a leaf for `localhost` and
/// `127.0.0.1` that it signed (`leaf.pem`, `leaf.key`), each valid two days.
pub(super) fn generate_certificates(dir: &Path) -> io::Result<()> {
    std::fs::write(dir.join("openssl.cnf"), OPENSSL_CONFIG)?;
    let openssl = |args: &[&str]| -> io::Result<()> {
        let status = Command::new("openssl")
            .args(args)
            .current_dir(dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?;
        if status.success() {
            Ok(())
        } else {
            Err(io::Error::other("openssl failed"))
        }
    };
    openssl(&["genrsa", "-out", "root.key", "2048"])?;
    openssl(&[
        "req",
        "-x509",
        "-new",
        "-key",
        "root.key",
        "-sha256",
        "-days",
        "2",
        "-config",
        "openssl.cnf",
        "-extensions",
        "root",
        "-subj",
        "/CN=mintswarm test root",
        "-out",
        "root.pem",
    ])?;
    openssl(&["genrsa", "-out", "leaf.key", "2048"])?;
    openssl(&[
        "req",
        "-new",
        "-key",
        "leaf.key",
        "-config",
        "openssl.cnf",
        "-subj",
        "/CN=localhost",
        "-out",
        "leaf.csr",
    ])?;
    openssl(&[
        "x509",
        "-req",
        "-in",
        "leaf.csr",
        "-CA",
        "root.pem",
        "-CAkey",
        "root.key",
        "-set_serial",
        "2",
        "-days",
        "2",
        "-sha256",
        "-extfile",
        "openssl.cnf",
        "-extensions",
        "leaf",
        "-out",
        "leaf.pem",
    ])
}

/// The git host's TLS config: the leaf and its key from `certs`, over HTTP/1.1.
pub(super) fn server_config(certs: &Path) -> io::Result<ServerConfig> {
    let invalid = |_| io::Error::new(io::ErrorKind::InvalidData, "the leaf does not load");
    let chain = vec![CertificateDer::from_pem_file(certs.join("leaf.pem")).map_err(invalid)?];
    let key = PrivateKeyDer::from_pem_file(certs.join("leaf.key")).map_err(invalid)?;
    let mut config = ServerConfig::builder_with_provider(Arc::new(ring::default_provider()))
        .with_safe_default_protocol_versions()
        .map_err(|_| io::Error::other("no TLS protocol version"))?
        .with_no_client_auth()
        .with_single_cert(chain, key)
        .map_err(|_| io::Error::other("the leaf is refused"))?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(config)
}

/// A TCP listener whose connections are served over TLS; a connection whose handshake fails or
/// takes longer than [`HANDSHAKE`] is dropped.
pub(super) struct TlsListener {
    tcp: TcpListener,
    acceptor: TlsAcceptor,
}

impl TlsListener {
    pub(super) fn new(tcp: TcpListener, config: ServerConfig) -> Self {
        Self {
            tcp,
            acceptor: TlsAcceptor::from(Arc::new(config)),
        }
    }
}

impl axum::serve::Listener for TlsListener {
    type Io = TlsStream<TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            let Ok((stream, addr)) = self.tcp.accept().await else {
                continue;
            };
            if let Ok(Ok(stream)) =
                tokio::time::timeout(HANDSHAKE, self.acceptor.accept(stream)).await
            {
                return (stream, addr);
            }
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.tcp.local_addr()
    }
}

/// Serves one git request: counts it, checks its Basic credentials (a minted token for the
/// repository, with `contents: write` for receive-pack), and runs `git http-backend` for it as a
/// CGI program. A request without such credentials is 401 with a Basic challenge.
pub(super) async fn handle(State(shared): State<Arc<Shared>>, request: Request) -> Response {
    shared.state().git_requests += 1;
    let (parts, body) = request.into_parts();
    let path = parts.uri.path().to_owned();
    let query = parts.uri.query().unwrap_or_default().to_owned();
    let prefix = format!("/{}/{}.git/", shared.owner, shared.repo);
    if !path.starts_with(&prefix) {
        return refuse(StatusCode::NOT_FOUND, "Repository not found");
    }
    let push = path.ends_with("/git-receive-pack")
        || query
            .split('&')
            .any(|pair| pair == "service=git-receive-pack");
    let Some(user) = auth::git_user(&shared, &parts.headers, push) else {
        let mut response = refuse(StatusCode::UNAUTHORIZED, "Authentication required");
        response.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            HeaderValue::from_static("Basic realm=\"GitHub\""),
        );
        return response;
    };
    let Ok(body) = to_bytes(body, BODY_LIMIT).await else {
        return refuse(StatusCode::BAD_REQUEST, "Problems reading the body");
    };
    let header_of = |name: &str| {
        parts
            .headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
    };
    let mut command = tokio::process::Command::from(shared.git.command());
    command
        .envs([
            ("GIT_CONFIG_COUNT", "1"),
            ("GIT_CONFIG_KEY_0", "http.receivepack"),
            ("GIT_CONFIG_VALUE_0", "true"),
            ("GIT_HTTP_EXPORT_ALL", "1"),
            ("REMOTE_ADDR", "127.0.0.1"),
            ("REQUEST_METHOD", parts.method.as_str()),
            ("PATH_INFO", path.as_str()),
            ("QUERY_STRING", query.as_str()),
        ])
        .env("REMOTE_USER", user)
        .env("GIT_PROJECT_ROOT", &shared.project_root);
    for (variable, name) in [
        ("CONTENT_TYPE", "content-type"),
        ("HTTP_CONTENT_ENCODING", "content-encoding"),
        ("GIT_PROTOCOL", "git-protocol"),
    ] {
        if let Some(value) = header_of(name) {
            command.env(variable, value);
        }
    }
    command
        .env("CONTENT_LENGTH", body.len().to_string())
        .arg("http-backend")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let Ok(mut child) = command.spawn() else {
        return refuse(StatusCode::INTERNAL_SERVER_ERROR, "git http-backend failed");
    };
    let writer = child.stdin.take().map(|mut stdin| {
        tokio::spawn(async move {
            let _ = stdin.write_all(&body).await;
        })
    });
    let output = child.wait_with_output().await;
    if let Some(writer) = writer {
        let _ = writer.await;
    }
    match output {
        Ok(output) => cgi_response(&output.stdout),
        Err(_) => refuse(StatusCode::INTERNAL_SERVER_ERROR, "git http-backend failed"),
    }
}

/// The response a CGI program's output `out` describes: its headers up to the first empty line,
/// `Status` read as the status, and the rest as the body.
fn cgi_response(out: &[u8]) -> Response {
    let (head, body) = match find(out, b"\r\n\r\n") {
        Some(at) => (&out[..at], &out[at + 4..]),
        None => match find(out, b"\n\n") {
            Some(at) => (&out[..at], &out[at + 2..]),
            None => (out, &out[out.len()..]),
        },
    };
    let mut response = Response::new(Body::from(body.to_vec()));
    for line in String::from_utf8_lossy(head).lines() {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        if name.eq_ignore_ascii_case("status") {
            let code = value.split(' ').next().unwrap_or_default();
            *response.status_mut() = code.parse().unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        } else if let (Ok(name), Ok(value)) = (
            HeaderName::try_from(name.trim()),
            HeaderValue::try_from(value),
        ) {
            response.headers_mut().append(name, value);
        }
    }
    response
}

/// Where `needle` first starts in `haystack`.
fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// Runs `git` in the bare repository with `args`, answering its trimmed standard output when it
/// succeeds.
async fn run(shared: &Shared, args: &[&str]) -> Option<String> {
    let output = shared.git.tokio_command().args(args).output().await.ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// The object `revision` names, if the repository resolves it.
pub(super) async fn rev_parse(shared: &Shared, revision: &str) -> Option<String> {
    run(
        shared,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            revision,
        ],
    )
    .await
    .filter(|sha| is_sha(sha))
}

/// The type of the object `sha` (`commit`, `tree`, `blob` or `tag`), if the repository holds it.
pub(super) async fn object_type(shared: &Shared, sha: &str) -> Option<String> {
    run(shared, &["cat-file", "-t", sha]).await
}

/// The tree of the commit `sha`, if the repository holds a commit with that id.
pub(super) async fn commit_tree_id(shared: &Shared, sha: &str) -> Option<String> {
    if object_type(shared, sha).await.as_deref() != Some("commit") {
        return None;
    }
    rev_parse(shared, &format!("{sha}^{{tree}}")).await
}

/// An entry of a tree as `git ls-tree` lists it: mode (`040000` for a tree, as GitHub writes
/// it), type, id and name.
pub(super) struct TreeEntry {
    pub(super) mode: String,
    pub(super) kind: String,
    pub(super) sha: String,
    pub(super) name: String,
}

/// The entries of the tree `sha`, without recursion, if the repository holds a tree with that
/// id.
pub(super) async fn tree_entries(shared: &Shared, sha: &str) -> Option<Vec<TreeEntry>> {
    if object_type(shared, sha).await.as_deref() != Some("tree") {
        return None;
    }
    let output = shared
        .git
        .tokio_command()
        .args(["ls-tree", "-z", "--end-of-options", sha])
        .output()
        .await
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let listing = String::from_utf8(output.stdout).ok()?;
    listing
        .split('\0')
        .filter(|line| !line.is_empty())
        .map(|line| {
            let (head, name) = line.split_once('\t')?;
            let mut fields = head.split(' ');
            let (mode, kind, sha) = (fields.next()?, fields.next()?, fields.next()?);
            Some(TreeEntry {
                mode: mode.to_owned(),
                kind: kind.to_owned(),
                sha: sha.to_owned(),
                name: name.to_owned(),
            })
        })
        .collect()
}

/// A new commit of `tree` with `parents` and `message`, by a fixed author and committer.
pub(super) async fn commit_tree(
    shared: &Shared,
    tree: &str,
    parents: &[String],
    message: &str,
) -> Option<String> {
    let mut command = shared.git.tokio_command();
    command
        .envs([
            ("GIT_AUTHOR_NAME", "fake-github"),
            ("GIT_AUTHOR_EMAIL", "fake-github@localhost"),
            ("GIT_COMMITTER_NAME", "fake-github"),
            ("GIT_COMMITTER_EMAIL", "fake-github@localhost"),
        ])
        .args(["commit-tree", tree]);
    for parent in parents {
        command.args(["-p", parent]);
    }
    let output = command.arg("-m").arg(message).output().await.ok()?;
    let sha = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (output.status.success() && is_sha(&sha)).then_some(sha)
}

/// Whether `name` is a well-formed ref name.
pub(super) async fn is_ref_name(shared: &Shared, name: &str) -> bool {
    run(shared, &["check-ref-format", name]).await.is_some()
}

/// Creates the ref `name` at `sha`; `false` if it exists already or cannot be written.
pub(super) async fn create_ref(shared: &Shared, name: &str, sha: &str) -> bool {
    run(shared, &["update-ref", name, sha, ZERO_ID])
        .await
        .is_some()
}

/// The ref the repository's `HEAD` points at, its default branch.
pub(super) async fn head_target(shared: &Shared) -> Option<String> {
    run(shared, &["symbolic-ref", "--quiet", "HEAD"]).await
}
