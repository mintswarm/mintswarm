//! A local TLS git server, and the trusted root of the runner config's `github.ca_file`: a fetch
//! and a push succeed when the store's settings name the root that signed the server's
//! certificate, fail when they do not, and leave no `sslCAInfo` entry in the store's config.
//!
//! [`TlsGitServer`] serves bare repositories over smart HTTP: `git http-backend` behind axum,
//! over a `tokio-rustls` listener on `127.0.0.1`, on a runtime thread of its own. Its root and
//! leaf certificate are generated with `openssl` into a temporary directory.

use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderName, HeaderValue, StatusCode};
use axum::response::Response;
use mintswarm_config::load_runner_config;
use mintswarm_domain::plane::Credential;
use mintswarm_domain::retry::RetryPolicy;
use mintswarm_domain::vcs::{BranchName, PushOutcome, RefOrId, Remote, RemoteHead, Vcs};
use tempfile::TempDir;
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::crypto::ring;
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio_rustls::server::TlsStream;
use tokio_stream::StreamExt;

use super::{Fixture, text};
use crate::exec::git::{GitError, GitHostSettings, GitStore};

/// The longest a TLS handshake may take before the connection is dropped.
const HANDSHAKE: Duration = Duration::from_secs(10);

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

/// A local smart-HTTP git server over TLS, serving each repository it is given at
/// `https://localhost:<port>/<owner>/<name>.git`. It stops when dropped.
pub(crate) struct TlsGitServer {
    port: u16,
    /// The certificates, and the project root whose entries link to the served repositories.
    dir: TempDir,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl TlsGitServer {
    /// Serves `repository`, a bare repository, at `https://localhost:<port>/<owner_name>.git`,
    /// receive-pack included.
    pub(crate) fn start(repository: &Path, owner_name: &str) -> TlsGitServer {
        let dir = TempDir::new().unwrap();
        let certs = dir.path().join("certs");
        std::fs::create_dir(&certs).unwrap();
        generate_certificates(&certs);
        let project_root = dir.path().join("repos");
        let link = project_root.join(format!("{owner_name}.git"));
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(repository, &link).unwrap();

        let config = server_config(&certs);
        let (stop, stopped) = oneshot::channel::<()>();
        let (bound, port) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async move {
                let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
                bound.send(tcp.local_addr().unwrap().port()).unwrap();
                let listener = TlsListener {
                    tcp,
                    acceptor: TlsAcceptor::from(Arc::new(config)),
                };
                let app = Router::new()
                    .fallback(http_backend)
                    .with_state(Arc::new(project_root));
                axum::serve(listener, app)
                    .with_graceful_shutdown(async move {
                        let _ = stopped.await;
                    })
                    .await
                    .unwrap();
            });
        });
        let port = port.recv().unwrap();
        TlsGitServer {
            port,
            dir,
            stop: Some(stop),
            thread: Some(thread),
        }
    }

    /// The git host the server is on: `localhost:<port>`.
    pub(crate) fn host(&self) -> String {
        format!("localhost:{}", self.port)
    }

    /// The URL of the repository served as `owner_name`.
    pub(crate) fn url(&self, owner_name: &str) -> String {
        format!("https://{}/{owner_name}.git", self.host())
    }

    /// The generated root that signed the server's certificate, in PEM.
    pub(crate) fn root(&self) -> PathBuf {
        self.dir.path().join("certs/root.pem")
    }
}

impl Drop for TlsGitServer {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Generates, in `dir`, a root (`root.pem`, `root.key`) and a leaf for `localhost` and
/// `127.0.0.1` that it signed (`leaf.pem`, `leaf.key`), each valid two days.
fn generate_certificates(dir: &Path) {
    std::fs::write(dir.join("openssl.cnf"), OPENSSL_CONFIG).unwrap();
    let openssl = |args: &[&str]| {
        let output = Command::new("openssl")
            .args(args)
            .current_dir(dir)
            .stdin(Stdio::null())
            .output()
            .expect("openssl is needed on PATH to generate the test certificates");
        assert!(
            output.status.success(),
            "openssl {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    openssl(&["genrsa", "-out", "root.key", "2048"]);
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
    ]);
    openssl(&["genrsa", "-out", "leaf.key", "2048"]);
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
    ]);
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
    ]);
}

/// The server's TLS config: the leaf and its key from `certs`, over HTTP/1.1.
fn server_config(certs: &Path) -> ServerConfig {
    let chain = vec![CertificateDer::from_pem_file(certs.join("leaf.pem")).unwrap()];
    let key = PrivateKeyDer::from_pem_file(certs.join("leaf.key")).unwrap();
    let mut config = ServerConfig::builder_with_provider(Arc::new(ring::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(chain, key)
        .unwrap();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    config
}

/// A TCP listener whose connections are served over TLS; a connection whose handshake fails or
/// takes longer than [`HANDSHAKE`] is dropped.
struct TlsListener {
    tcp: TcpListener,
    acceptor: TlsAcceptor,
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

/// Runs `git http-backend` as a CGI program for `request`, on the repositories under
/// `project_root`, with receive-pack on: the request's method, path, query, content type,
/// length, encoding and protocol go in its environment, its body is streamed to its standard
/// input, and its CGI headers, `Status` included, become the response's.
async fn http_backend(State(project_root): State<Arc<PathBuf>>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let header = |name: &str| {
        parts
            .headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
    };
    let mut command = tokio::process::Command::new("git");
    command.env_clear();
    if let Some(path) = std::env::var_os("PATH") {
        command.env("PATH", path);
    }
    command
        .envs([
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
            ("GIT_CONFIG_COUNT", "1"),
            ("GIT_CONFIG_KEY_0", "http.receivepack"),
            ("GIT_CONFIG_VALUE_0", "true"),
            ("GIT_HTTP_EXPORT_ALL", "1"),
            ("REMOTE_USER", "x-access-token"),
            ("REMOTE_ADDR", "127.0.0.1"),
            ("REQUEST_METHOD", parts.method.as_str()),
            ("PATH_INFO", parts.uri.path()),
            ("QUERY_STRING", parts.uri.query().unwrap_or_default()),
        ])
        .env("GIT_PROJECT_ROOT", project_root.as_os_str());
    for (variable, name) in [
        ("CONTENT_TYPE", "content-type"),
        ("CONTENT_LENGTH", "content-length"),
        ("HTTP_CONTENT_ENCODING", "content-encoding"),
        ("GIT_PROTOCOL", "git-protocol"),
    ] {
        if let Some(value) = header(name) {
            command.env(variable, value);
        }
    }
    command
        .arg("http-backend")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let writer = tokio::spawn(async move {
        let mut chunks = body.into_data_stream();
        while let Some(Ok(chunk)) = chunks.next().await {
            if stdin.write_all(&chunk).await.is_err() {
                break;
            }
        }
    });
    let output = child.wait_with_output().await.unwrap();
    let _ = writer.await;
    cgi_response(&output.stdout)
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

/// The store settings a `runner.yaml` in `runner_dir` with `github` set to `github` gives.
fn settings_from_runner_yaml(runner_dir: &Path, github: &str) -> GitHostSettings {
    let text = format!("github: {github}\n");
    std::fs::write(runner_dir.join("runner.yaml"), &text).unwrap();
    let read = std::fs::read_to_string(runner_dir.join("runner.yaml")).unwrap();
    let config = load_runner_config(&read).unwrap();
    GitHostSettings::from_config(&config, runner_dir)
}

/// A push credential the server never asks for.
fn credential() -> Credential {
    Credential {
        token: "unused-by-the-test-server".to_owned(),
        expires_at: "2099-01-01T00:00:00Z".to_owned(),
        permissions: vec!["contents:write".to_owned()],
    }
}

/// Whether `branch` is in the repository at `git_dir`.
fn has_branch(git_dir: &Path, branch: &str) -> bool {
    super::fixture_command(Some(git_dir))
        .args(["rev-parse", "--verify", "--quiet"])
        .arg(format!("refs/heads/{branch}"))
        .output()
        .unwrap()
        .status
        .success()
}

/// Whether `error` is a failed git command, as a fetch or a push the server's certificate is
/// not trusted for fails.
fn is_git_failure(error: &GitError) -> bool {
    matches!(
        error,
        GitError::Git { .. } | GitError::FetchExhausted { .. }
    )
}

#[test]
fn fetch_and_push_trust_only_the_configured_root() {
    let fixture = Fixture::new();
    let server = TlsGitServer::start(&fixture.source, "o/r");
    let runner = TempDir::new().unwrap();
    std::fs::create_dir(runner.path().join("certs")).unwrap();
    std::fs::copy(server.root(), runner.path().join("certs/root.pem")).unwrap();
    let trusted = settings_from_runner_yaml(
        runner.path(),
        &format!("{{git: \"{}\", ca_file: certs/root.pem}}", server.host()),
    );
    assert_eq!(
        trusted.ca_file.as_deref(),
        Some(runner.path().join("certs/root.pem").as_path())
    );
    let untrusted =
        settings_from_runner_yaml(runner.path(), &format!("{{git: \"{}\"}}", server.host()));
    assert_eq!(untrusted.ca_file, None);

    let mut store = fixture.store("tls");
    store.set_retry_policy(RetryPolicy {
        attempts: 1,
        ..RetryPolicy::default()
    });
    let remote = Remote {
        name: "origin".to_owned(),
        url: server.url("o/r"),
    };
    let wants = [RefOrId::Ref("refs/heads/main".to_owned())];

    store.set_git_host(trusted);
    let fetched = store.fetch(&remote, &wants, None).unwrap();
    assert_eq!(fetched.refs[0].id, fixture.main);
    let pushed = store
        .push(
            &BranchName("mintswarm/trusted".to_owned()),
            &fixture.main,
            RemoteHead::Absent,
            &remote,
            &credential(),
        )
        .unwrap();
    assert_eq!(pushed, PushOutcome::Pushed(fixture.main.clone()));
    assert!(has_branch(&fixture.source, "mintswarm/trusted"));

    store.set_git_host(untrusted);
    let refused = store.fetch(&remote, &wants, None).unwrap_err();
    assert!(is_git_failure(&refused), "{refused:?}");
    let refused = store
        .push(
            &BranchName("mintswarm/untrusted".to_owned()),
            &fixture.main,
            RemoteHead::Absent,
            &remote,
            &credential(),
        )
        .unwrap_err();
    assert!(is_git_failure(&refused), "{refused:?}");
    assert!(!has_branch(&fixture.source, "mintswarm/untrusted"));

    assert_no_ssl_ca_info(&store);
}

/// The store's own config exists, is not empty, and holds no `sslCAInfo` entry in any case.
fn assert_no_ssl_ca_info(store: &GitStore) {
    let config = std::fs::read_to_string(store.path().join("config")).unwrap();
    assert!(!config.trim().is_empty());
    assert!(
        !config.to_ascii_lowercase().contains("sslcainfo"),
        "{config}"
    );
    let listed = text(&super::fixture_git(store.path(), &["config", "--list"]));
    assert!(
        !listed.to_ascii_lowercase().contains("sslcainfo"),
        "{listed}"
    );
}
