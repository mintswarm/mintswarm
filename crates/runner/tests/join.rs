//! `mintswarm-runner join <connection string>` against the fake plane: over TLS through a
//! terminator whose chain a generated CA signed, with the CA pinned, and over plain http to
//! loopback; the pin checked before any RPC, the files written, the token never stored, a
//! non-loopback http URL refused, and `Register`'s refusals each named.
//!
//! The certificates are generated with the `openssl` CLI, as `src/exec/git/tests/tls.rs` does,
//! and the fingerprints are read with it too, so the format is checked independently of the
//! runner's own code. The connection strings are encoded here by hand.

#![cfg(test)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ::ring::signature::Ed25519KeyPair;
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use mintswarm_config::load_runner_config;
use mintswarm_proto::common::v1::Secret;
use mintswarm_proto::fakes::plane::{FakePlane, RunningFakePlane};
use mintswarm_proto::runner::v1::runner_service_client::RunnerServiceClient;
use mintswarm_proto::runner::v1::{
    ASSERTION_TYPE, AuthenticateRequest, ProjectRepository, RegisterRequest, Repository,
};
use mintswarm_runner::join::{self, JoinError};
use mintswarm_runner::plane_channel::{self, ChannelError, Fingerprint, Trust};
use mintswarm_runner::runner_dir;
use serde_json::json;
use tempfile::TempDir;
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::crypto::ring;
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tonic::transport::Endpoint;

/// The binary under test.
const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-runner");

/// The registration token the fake plane seeds.
const TOKEN: &str = "join-test-registration-token-5f1c";

/// The longest a TLS handshake at the terminator may take.
const HANDSHAKE: Duration = Duration::from_secs(10);

/// The `openssl` config of the generated certificates.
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
[other]
basicConstraints = critical, CA:FALSE
keyUsage = critical, digitalSignature, keyEncipherment
extendedKeyUsage = serverAuth
subjectAltName = DNS:other.test
subjectKeyIdentifier = hash
authorityKeyIdentifier = keyid
";

/// Generated certificates: two CAs, `ca_a.pem` and `ca_b.pem`; a leaf for `localhost` and
/// `127.0.0.1` that `ca_a` signed, `leaf.pem`; and a leaf for `other.test` only that `ca_a`
/// signed, `other.pem`; each with its `.key`.
struct Certificates {
    dir: TempDir,
}

impl Certificates {
    fn generate() -> Certificates {
        let dir = TempDir::new().unwrap();
        std::fs::write(dir.path().join("openssl.cnf"), OPENSSL_CONFIG).unwrap();
        let certificates = Certificates { dir };
        for ca in ["ca_a", "ca_b"] {
            certificates.openssl(&["genrsa", "-out", &format!("{ca}.key"), "2048"]);
            certificates.openssl(&[
                "req",
                "-x509",
                "-new",
                "-key",
                &format!("{ca}.key"),
                "-sha256",
                "-days",
                "2",
                "-config",
                "openssl.cnf",
                "-extensions",
                "root",
                "-subj",
                &format!("/CN=mintswarm test {ca}"),
                "-out",
                &format!("{ca}.pem"),
            ]);
        }
        for (leaf, extensions) in [("leaf", "leaf"), ("other", "other")] {
            certificates.openssl(&["genrsa", "-out", &format!("{leaf}.key"), "2048"]);
            certificates.openssl(&[
                "req",
                "-new",
                "-key",
                &format!("{leaf}.key"),
                "-config",
                "openssl.cnf",
                "-subj",
                "/CN=localhost",
                "-out",
                &format!("{leaf}.csr"),
            ]);
            certificates.openssl(&[
                "x509",
                "-req",
                "-in",
                &format!("{leaf}.csr"),
                "-CA",
                "ca_a.pem",
                "-CAkey",
                "ca_a.key",
                "-set_serial",
                "2",
                "-days",
                "2",
                "-sha256",
                "-extfile",
                "openssl.cnf",
                "-extensions",
                extensions,
                "-out",
                &format!("{leaf}.pem"),
            ]);
        }
        certificates
    }

    fn openssl(&self, args: &[&str]) -> Output {
        let output = Command::new("openssl")
            .args(args)
            .current_dir(self.dir.path())
            .stdin(Stdio::null())
            .output()
            .expect("openssl is needed on PATH to generate the test certificates");
        assert!(
            output.status.success(),
            "openssl {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        output
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// The SHA-256 fingerprint of the certificate `name`, as `openssl` prints it, in lowercase
    /// hexadecimal without colons.
    fn fingerprint(&self, name: &str) -> String {
        let output = self.openssl(&["x509", "-noout", "-fingerprint", "-sha256", "-in", name]);
        let text = String::from_utf8(output.stdout).unwrap();
        let (_, hex) = text.trim().split_once('=').expect("a fingerprint line");
        hex.replace(':', "").to_lowercase()
    }
}

/// A TLS terminator in front of the fake plane: it serves `chain` over TLS with ALPN `h2`, and
/// forwards each connection whose handshake succeeded to the plane, counting them.
struct Terminator {
    port: u16,
    forwarded: Arc<AtomicUsize>,
    task: JoinHandle<()>,
}

impl Terminator {
    /// Serve the certificates `chain` (the leaf first) with the leaf's `key`, in front of `plane`.
    async fn start(certificates: &Certificates, chain: &[&str], key: &str, plane: &str) -> Self {
        let chain = chain
            .iter()
            .map(|name| CertificateDer::from_pem_file(certificates.path(name)).unwrap())
            .collect();
        let key = PrivateKeyDer::from_pem_file(certificates.path(key)).unwrap();
        let mut config = ServerConfig::builder_with_provider(Arc::new(ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(chain, key)
            .unwrap();
        config.alpn_protocols = vec![b"h2".to_vec()];
        let acceptor = TlsAcceptor::from(Arc::new(config));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let forwarded = Arc::new(AtomicUsize::new(0));
        let plane = plane.strip_prefix("http://").unwrap().to_owned();
        let count = forwarded.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((tcp, _)) = listener.accept().await else {
                    continue;
                };
                let acceptor = acceptor.clone();
                let plane = plane.clone();
                let count = count.clone();
                tokio::spawn(async move {
                    let Ok(Ok(mut tls)) =
                        tokio::time::timeout(HANDSHAKE, acceptor.accept(tcp)).await
                    else {
                        return;
                    };
                    count.fetch_add(1, Ordering::SeqCst);
                    let mut upstream = TcpStream::connect(plane).await.unwrap();
                    let _ = tokio::io::copy_bidirectional(&mut tls, &mut upstream).await;
                });
            }
        });
        Terminator {
            port,
            forwarded,
            task,
        }
    }

    /// The URL runners join through.
    fn url(&self) -> String {
        format!("https://localhost:{}", self.port)
    }

    fn forwarded(&self) -> usize {
        self.forwarded.load(Ordering::SeqCst)
    }
}

impl Drop for Terminator {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The project's repository.
fn repository() -> ProjectRepository {
    ProjectRepository {
        repo_key: "app".to_owned(),
        remote: "git@github.com:o/app.git".to_owned(),
        work_branch: "main".to_owned(),
    }
}

/// A fake plane with [`TOKEN`] valid for an hour.
fn plane() -> FakePlane {
    FakePlane::new("acme", [repository()])
        .registration_token(TOKEN, SystemTime::now() + Duration::from_secs(3600))
}

/// A connection string, encoded here by hand.
fn connection_string(url: &str, token: &str, fingerprint: Option<&str>) -> String {
    let mut payload = json!({"url": url, "token": token});
    if let Some(fingerprint) = fingerprint {
        payload["ca_fingerprint"] = json!(fingerprint);
    }
    format!("msw1_{}", URL_SAFE_NO_PAD.encode(payload.to_string()))
}

/// A fresh, empty directory `runner` in a temporary directory.
fn runner_dir() -> (TempDir, PathBuf) {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().canonicalize().unwrap().join("runner");
    std::fs::create_dir(&dir).unwrap();
    (tmp, dir)
}

/// `mintswarm-runner --work-dir <dir> join <connection>`, on a blocking thread.
async fn run_join(dir: &Path, connection: &str) -> Output {
    let dir = dir.to_owned();
    let connection = connection.to_owned();
    tokio::task::spawn_blocking(move || {
        Command::new(BIN)
            .arg("--work-dir")
            .arg(&dir)
            .arg("join")
            .arg(&connection)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    })
    .await
    .unwrap()
}

/// Every file under `dir`, recursively.
fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let kind = entry.file_type().unwrap();
        if kind.is_dir() {
            files.extend(files_under(&entry.path()));
        } else if kind.is_file() {
            files.push(entry.path());
        }
    }
    files
}

/// The entries at the top of `dir`, sorted.
fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// Check what a successful join wrote into `dir` against the plane `running` joined at `url`:
/// `key.ed25519` with mode 0600, a key the plane registered, and `runner.yaml` with the plane's
/// answer.
async fn check_joined(dir: &Path, running: &RunningFakePlane, url: &str) {
    let key = dir.join(runner_dir::KEY_FILE);
    let mode = std::fs::metadata(&key).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "{mode:o}");

    let config = runner_dir::read_config(dir).unwrap();
    assert_eq!(config.plane_address(), Some(url));
    assert_eq!(config.runner_id(), Some("runner-1"));
    assert_eq!(config.audience(), Some(running.audience()));
    let text = std::fs::read_to_string(dir.join(runner_dir::RUNNER_YAML)).unwrap();
    assert_eq!(load_runner_config(&text).unwrap(), config);

    // The key is an Ed25519 PKCS#8 key in PEM, and the plane holds its public key: an EdDSA
    // assertion signed with it, built here by hand, authenticates as the runner.
    let pem = std::fs::read_to_string(&key).unwrap();
    let body: String = pem
        .lines()
        .filter(|line| !line.starts_with("-----"))
        .collect();
    assert!(pem.starts_with("-----BEGIN PRIVATE KEY-----\n"), "{pem}");
    let der = STANDARD.decode(body).unwrap();
    let signer = Ed25519KeyPair::from_pkcs8(&der).expect("an Ed25519 PKCS#8 key");
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let claims = json!({
        "iss": "runner-1",
        "sub": "runner-1",
        "aud": running.audience(),
        "iat": now,
        "exp": now + 300,
        "jti": "join-test",
    });
    let signing_input = format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(json!({"alg": "EdDSA", "typ": "JWT"}).to_string()),
        URL_SAFE_NO_PAD.encode(claims.to_string())
    );
    let signature = signer.sign(signing_input.as_bytes());
    let assertion = format!(
        "{signing_input}.{}",
        URL_SAFE_NO_PAD.encode(signature.as_ref())
    );
    let channel = Endpoint::from_shared(running.url().to_owned())
        .unwrap()
        .connect()
        .await
        .unwrap();
    RunnerServiceClient::new(channel)
        .authenticate(AuthenticateRequest {
            client_assertion_type: ASSERTION_TYPE.to_owned(),
            client_assertion: Some(Secret { value: assertion }),
        })
        .await
        .expect("the plane registered the key join wrote");
}

#[tokio::test(flavor = "multi_thread")]
async fn join_with_a_wrong_fingerprint_fails_before_any_rpc() {
    let certificates = Certificates::generate();
    let running = plane().start().await.unwrap();
    let terminator = Terminator::start(
        &certificates,
        &["leaf.pem", "ca_a.pem"],
        "leaf.key",
        running.url(),
    )
    .await;
    let other = certificates.fingerprint("ca_b.pem");
    let (_tmp, dir) = runner_dir();

    let output = run_join(
        &dir,
        &connection_string(&terminator.url(), TOKEN, Some(&other)),
    )
    .await;

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    let expected = ChannelError::FingerprintNotInChain(Fingerprint::parse(&other).unwrap());
    assert!(stderr.contains(&expected.to_string()), "{stderr}");
    assert_eq!(terminator.forwarded(), 0, "a connection reached the plane");
    assert!(names_in(&dir).is_empty(), "{:?}", names_in(&dir));
}

#[tokio::test(flavor = "multi_thread")]
async fn join_over_tls_with_a_fingerprint_writes_key_runner_yaml_and_ca_pem() {
    let certificates = Certificates::generate();
    let running = plane().start().await.unwrap();
    let terminator = Terminator::start(
        &certificates,
        &["leaf.pem", "ca_a.pem"],
        "leaf.key",
        running.url(),
    )
    .await;
    let fingerprint = certificates.fingerprint("ca_a.pem");
    let (_tmp, dir) = runner_dir();
    let url = terminator.url();

    let output = run_join(&dir, &connection_string(&url, TOKEN, Some(&fingerprint))).await;

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("runner-1"), "{stdout}");
    assert!(terminator.forwarded() >= 1);
    check_joined(&dir, &running, &url).await;
    assert_eq!(
        std::fs::read(dir.join(runner_dir::CA_FILE)).unwrap(),
        std::fs::read(certificates.path("ca_a.pem")).unwrap()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn join_over_loopback_http_writes_no_ca_pem() {
    let running = plane().start().await.unwrap();
    let (_tmp, dir) = runner_dir();

    let output = run_join(&dir, &connection_string(running.url(), TOKEN, None)).await;

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    check_joined(&dir, &running, running.url()).await;
    assert!(!dir.join(runner_dir::CA_FILE).exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn join_leaves_no_file_holding_the_registration_token() {
    let certificates = Certificates::generate();
    let running = plane().start().await.unwrap();
    let terminator = Terminator::start(
        &certificates,
        &["leaf.pem", "ca_a.pem"],
        "leaf.key",
        running.url(),
    )
    .await;
    let fingerprint = certificates.fingerprint("ca_a.pem");
    let (_tls_tmp, tls_dir) = runner_dir();
    let (_http_tmp, http_dir) = runner_dir();

    let tls = run_join(
        &tls_dir,
        &connection_string(&terminator.url(), TOKEN, Some(&fingerprint)),
    )
    .await;
    let http = run_join(&http_dir, &connection_string(running.url(), TOKEN, None)).await;

    for (output, dir) in [(tls, &tls_dir), (http, &http_dir)] {
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!String::from_utf8_lossy(&output.stdout).contains(TOKEN));
        let files = files_under(dir);
        assert!(
            files
                .iter()
                .any(|file| file.ends_with(runner_dir::KEY_FILE))
        );
        assert!(
            files.iter().any(|file| file.ends_with("runner.sqlite")),
            "the store's files are scanned too: {files:?}"
        );
        for file in files {
            let bytes = std::fs::read(&file).unwrap();
            assert!(
                !bytes
                    .windows(TOKEN.len())
                    .any(|window| window == TOKEN.as_bytes()),
                "{} holds the registration token",
                file.display()
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn join_refuses_a_non_loopback_http_url() {
    let (_tmp, dir) = runner_dir();
    let url = "http://192.0.2.1:1";

    let output = run_join(&dir, &connection_string(url, TOKEN, None)).await;

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    let expected = ChannelError::PlainHttpNotLoopback(url.to_owned());
    assert!(stderr.contains(&expected.to_string()), "{stderr}");
    assert!(names_in(&dir).is_empty(), "{:?}", names_in(&dir));
}

#[tokio::test(flavor = "multi_thread")]
async fn register_refusals_name_their_cause() {
    // UNAUTHENTICATED: an unknown token, through the binary.
    let running = plane().start().await.unwrap();
    let (_tmp, dir) = runner_dir();
    let output = run_join(&dir, &connection_string(running.url(), "unknown", None)).await;
    assert!(!output.status.success());
    let unauthenticated = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        unauthenticated.contains(&JoinError::TokenRefused.to_string()),
        "{unauthenticated}"
    );
    assert!(names_in(&dir).is_empty(), "{:?}", names_in(&dir));

    // upgrade_required: a plane whose minimum minor is above the runner's, through the binary.
    let newer = plane().min_protocol_minor(1).start().await.unwrap();
    let (_tmp, dir) = runner_dir();
    let output = run_join(&dir, &connection_string(newer.url(), TOKEN, None)).await;
    assert!(!output.status.success());
    let upgrade = String::from_utf8_lossy(&output.stderr).into_owned();
    let upgrade_cause = JoinError::UpgradeRequired(String::new()).to_string();
    let upgrade_cause = upgrade_cause.trim_end_matches(" ()");
    assert!(upgrade.contains(upgrade_cause), "{upgrade}");
    assert!(names_in(&dir).is_empty(), "{:?}", names_in(&dir));

    // repository_mismatch: a remote outside the project, through `join::register`.
    let connected = plane_channel::connect(running.url(), Trust::WebRoots)
        .await
        .unwrap();
    let request = RegisterRequest {
        registration_token: Some(Secret {
            value: TOKEN.to_owned(),
        }),
        public_key: vec![7; 32],
        repositories: vec![Repository {
            repo_key: "app".to_owned(),
            remote: "git@github.com:o/other.git".to_owned(),
        }],
        runner_version: "0.1.0".to_owned(),
        ..RegisterRequest::default()
    };
    let error = join::register(connected.channel, request)
        .await
        .unwrap_err();
    assert!(
        matches!(error, JoinError::RepositoryMismatch(_)),
        "{error:?}"
    );
    let mismatch = error.to_string();

    assert_ne!(unauthenticated, upgrade);
    assert!(!unauthenticated.contains(&mismatch));
    assert!(!upgrade.contains(&mismatch));
    assert!(unauthenticated.contains("registration token"));
    assert!(upgrade.contains("newer mintswarm-runner"));
    assert!(mismatch.contains("not one of the project's"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pinned_ca_beside_a_leaf_it_did_not_sign_fails() {
    let certificates = Certificates::generate();
    let running = plane().start().await.unwrap();
    // `ca_a` signed the leaf; the chain carries `ca_b`, whose fingerprint is pinned.
    let terminator = Terminator::start(
        &certificates,
        &["leaf.pem", "ca_b.pem"],
        "leaf.key",
        running.url(),
    )
    .await;
    let pinned = Fingerprint::parse(&certificates.fingerprint("ca_b.pem")).unwrap();

    let error = plane_channel::connect(&terminator.url(), Trust::Pinned(pinned))
        .await
        .unwrap_err();

    assert!(matches!(error, ChannelError::Connect { .. }), "{error:?}");
    assert_eq!(terminator.forwarded(), 0, "a connection reached the plane");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pinned_ca_does_not_cover_another_host_name() {
    let certificates = Certificates::generate();
    let running = plane().start().await.unwrap();
    // The leaf names only `other.test`, and the runner connects to `localhost`.
    let terminator = Terminator::start(
        &certificates,
        &["other.pem", "ca_a.pem"],
        "other.key",
        running.url(),
    )
    .await;
    let pinned = Fingerprint::parse(&certificates.fingerprint("ca_a.pem")).unwrap();

    let error = plane_channel::connect(&terminator.url(), Trust::Pinned(pinned))
        .await
        .unwrap_err();

    assert!(matches!(error, ChannelError::Connect { .. }), "{error:?}");
    assert_eq!(terminator.forwarded(), 0, "a connection reached the plane");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_ca_file_is_the_only_root() {
    let certificates = Certificates::generate();
    let running = plane().start().await.unwrap();
    let terminator = Terminator::start(
        &certificates,
        &["leaf.pem", "ca_a.pem"],
        "leaf.key",
        running.url(),
    )
    .await;

    let connected = plane_channel::connect(
        &terminator.url(),
        Trust::CaFile(certificates.path("ca_a.pem")),
    )
    .await
    .expect("ca_a signed the leaf");
    assert_eq!(connected.pinned_ca, None);
    let refused = plane_channel::connect(
        &terminator.url(),
        Trust::CaFile(certificates.path("ca_b.pem")),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(refused, ChannelError::Connect { .. }),
        "{refused:?}"
    );
    let web = plane_channel::connect(&terminator.url(), Trust::WebRoots)
        .await
        .unwrap_err();
    assert!(matches!(web, ChannelError::Connect { .. }), "{web:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_ca_is_refused_over_plain_http() {
    let running = plane().start().await.unwrap();
    let pinned = Fingerprint::parse(&"ab".repeat(32)).unwrap();

    let error = plane_channel::connect(running.url(), Trust::Pinned(pinned))
        .await
        .unwrap_err();

    assert!(
        matches!(error, ChannelError::CaOverPlainHttp(_)),
        "{error:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn register_times_out_when_the_plane_never_answers() {
    // A loopback listener that accepts connections and never answers on them.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let silent = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((tcp, _)) = listener.accept().await {
            held.push(tcp);
        }
    });
    let connected = plane_channel::connect(&url, Trust::WebRoots).await.unwrap();
    let deadline = Duration::from_millis(200);
    let request = RegisterRequest {
        registration_token: Some(Secret {
            value: TOKEN.to_owned(),
        }),
        public_key: vec![7; 32],
        ..RegisterRequest::default()
    };

    let error = tokio::time::timeout(
        Duration::from_secs(10),
        join::register_within(connected.channel, request, deadline),
    )
    .await
    .expect("register_within returns at its deadline")
    .unwrap_err();

    assert!(
        matches!(error, JoinError::Timeout(d) if d == deadline),
        "{error:?}"
    );
    silent.abort();
}
