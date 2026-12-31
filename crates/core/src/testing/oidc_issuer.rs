//! An in-process OpenID Connect issuer for tests, behind the `test-fixtures` feature.
//!
//! [`FakeIssuer`] listens on `http://127.0.0.1:<port>`, which is its issuer identifier, on a
//! thread of its own, so any test runtime can reach it. It serves:
//!
//! - its metadata, with or without `device_authorization_endpoint`, and with its `issuer` or one
//!   endpoint overridden ([`FakeIssuer::set_metadata_issuer`], [`FakeIssuer::set_endpoint`]);
//! - a JWKS of one P-256 key that ring generates, replaced by [`FakeIssuer::rotate_key`];
//! - the authorise endpoint, which redirects at once to the request's `redirect_uri` with a code
//!   and its `state`, as a person who signs in would;
//! - the token endpoint, which checks the client's authentication, the code's `redirect_uri` and
//!   its PKCE verifier, and the device authorisation endpoint, whose grants stay pending until
//!   [`FakeIssuer::approve_devices`] or [`FakeIssuer::deny_devices`].
//!
//! It records the query of each authorise request ([`FakeIssuer::authorise_requests`]) and the
//! form of each device authorisation request ([`FakeIssuer::device_requests`]).
//!
//! The ID token it issues is the [`TokenSpec`] set by [`FakeIssuer::set_token`], signed with the
//! current key. [`FakeIssuer::sign`] signs any claims, and [`Signing`] gives a token signed by a
//! key not in the JWKS, with HS256, with `alg` `none`, or with a header `alg` the key does not
//! verify. [`FakeIssuer::stall`] and [`FakeIssuer::oversize`] make its answers slow or too large.

use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use axum::Router;
use axum::extract::{Form, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair as _};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::oneshot;

/// The client id the fake knows.
pub const CLIENT_ID: &str = "mintswarm-plane";
/// The client secret of a confidential client.
pub const CLIENT_SECRET: &str = "fake-oidc-client-secret";
/// The user code of every device grant.
pub const USER_CODE: &str = "WDJB-MJHT";

/// How the fake authenticates the plane's client at its token and device endpoints.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClientAuth {
    /// A public client: `client_id` in the form, no secret.
    Public,
    /// `client_secret_basic`.
    Basic,
    /// `client_secret_post`.
    Post,
}

/// What the next ID token the fake issues states. `None` keeps what the flow gives: the issuer
/// itself, the client id, the request's nonce and an expiry five minutes after the fake's time.
#[derive(Clone, Debug, Default)]
pub struct TokenSpec {
    /// `sub`.
    pub sub: String,
    /// `iss`, when not the fake's own issuer.
    pub iss: Option<String>,
    /// `aud`, when not the client id.
    pub aud: Option<Value>,
    /// `azp`, when set.
    pub azp: Option<String>,
    /// `nonce`, when not the request's; `Some(None)` leaves it out.
    pub nonce: Option<Option<String>>,
    /// `exp`, in seconds since the Unix epoch, when not five minutes after the fake's time.
    pub exp: Option<u64>,
    /// Further claims, such as `groups`, `email` or `name`.
    pub claims: Map<String, Value>,
}

impl TokenSpec {
    /// A token of subject `sub` stating `claims` beside.
    #[must_use]
    pub fn of(sub: &str, claims: Value) -> Self {
        Self {
            sub: sub.to_owned(),
            claims: claims.as_object().cloned().unwrap_or_default(),
            ..Self::default()
        }
    }
}

/// How [`FakeIssuer::sign_as`] signs a token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signing {
    /// With the current key, as the issuer does.
    Current,
    /// With a key that is not in the JWKS, under the current key's `kid`.
    ForeignKey,
    /// With HS256, keyed by the current key's public point, under its `kid`.
    Hs256,
    /// With `alg` `none` and no signature.
    None,
    /// Signed by the current key, but with a header naming RS256.
    MismatchedAlg,
}

/// One signing key.
struct Key {
    kid: String,
    pkcs8: Vec<u8>,
    x: String,
    y: String,
}

impl Key {
    fn generate(kid: &str) -> Self {
        let random = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &random)
            .expect("a P-256 key generates")
            .as_ref()
            .to_vec();
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &pkcs8, &random)
            .expect("the generated key reads");
        let point = pair.public_key().as_ref();
        Self {
            kid: kid.to_owned(),
            x: URL_SAFE_NO_PAD.encode(&point[1..33]),
            y: URL_SAFE_NO_PAD.encode(&point[33..65]),
            pkcs8,
        }
    }

    fn jwk(&self) -> Value {
        json!({
            "kty": "EC",
            "crv": "P-256",
            "use": "sig",
            "alg": "ES256",
            "kid": self.kid,
            "x": self.x,
            "y": self.y,
        })
    }
}

/// A code the authorise endpoint handed out.
struct Code {
    redirect_uri: String,
    challenge: String,
    nonce: Option<String>,
}

/// A device grant.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Device {
    Pending,
    Approved,
    Denied,
    Spent,
}

/// What the fake serves and has seen.
struct Shared {
    issuer: String,
    now: SystemTime,
    device_grant: bool,
    auth: ClientAuth,
    metadata_issuer: Option<String>,
    endpoints: BTreeMap<String, String>,
    key: Key,
    next_kid: u32,
    token: TokenSpec,
    codes: HashMap<String, Code>,
    devices: HashMap<String, Device>,
    serial: u64,
    stall: bool,
    oversize: bool,
    jwks_reads: usize,
    token_requests: usize,
    authorise_requests: Vec<HashMap<String, String>>,
    device_requests: Vec<HashMap<String, String>>,
    slow_down: bool,
}

/// An in-process OpenID Connect issuer; see the module docs.
pub struct FakeIssuer {
    shared: Arc<Mutex<Shared>>,
    issuer: String,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl std::fmt::Debug for FakeIssuer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeIssuer")
            .field("issuer", &self.issuer)
            .finish_non_exhaustive()
    }
}

impl Drop for FakeIssuer {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl FakeIssuer {
    /// A fake issuer, offering the device grant when `device_grant`, authenticating the plane's
    /// client by `auth`.
    ///
    /// # Panics
    ///
    /// When it cannot listen on 127.0.0.1.
    #[must_use]
    pub fn start(device_grant: bool, auth: ClientAuth) -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("the fake issuer listens");
        listener
            .set_nonblocking(true)
            .expect("the listener is non-blocking");
        let address: SocketAddr = listener.local_addr().expect("the listener has an address");
        let issuer = format!("http://{address}");
        let shared = Arc::new(Mutex::new(Shared {
            issuer: issuer.clone(),
            now: SystemTime::now(),
            device_grant,
            auth,
            metadata_issuer: None,
            endpoints: BTreeMap::new(),
            key: Key::generate("key-1"),
            next_kid: 2,
            token: TokenSpec::of("subject-1", json!({})),
            codes: HashMap::new(),
            devices: HashMap::new(),
            serial: 0,
            stall: false,
            oversize: false,
            jwks_reads: 0,
            token_requests: 0,
            authorise_requests: Vec::new(),
            device_requests: Vec::new(),
            slow_down: false,
        }));
        let (stop, stopped) = oneshot::channel::<()>();
        let served = Arc::clone(&shared);
        let thread = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("the fake issuer's runtime builds");
            runtime.block_on(async move {
                let router = Router::new()
                    .route("/.well-known/openid-configuration", get(metadata))
                    .route("/jwks", get(jwks))
                    .route("/authorize", get(authorise))
                    .route("/token", post(token))
                    .route("/device", post(device))
                    .with_state(served);
                if let Ok(listener) = tokio::net::TcpListener::from_std(listener) {
                    tokio::spawn(async move {
                        let _ = axum::serve(listener, router).await;
                    });
                }
                let _ = stopped.await;
            });
            runtime.shutdown_timeout(Duration::from_secs(1));
        });
        Self {
            shared,
            issuer,
            stop: Some(stop),
            thread: Some(thread),
        }
    }

    fn with<T>(&self, f: impl FnOnce(&mut Shared) -> T) -> T {
        f(&mut self.shared.lock().expect("the fake issuer is not poisoned"))
    }

    /// The issuer identifier, `http://127.0.0.1:<port>`.
    #[must_use]
    pub fn issuer(&self) -> &str {
        &self.issuer
    }

    /// Sets the fake's time, from which its tokens expire.
    pub fn set_now(&self, now: SystemTime) {
        self.with(|shared| shared.now = now);
    }

    /// Offers the device grant, or stops offering it.
    pub fn set_device_grant(&self, offered: bool) {
        self.with(|shared| shared.device_grant = offered);
    }

    /// Names `issuer` in the metadata instead of the fake's own.
    pub fn set_metadata_issuer(&self, issuer: &str) {
        self.with(|shared| shared.metadata_issuer = Some(issuer.to_owned()));
    }

    /// Names `url` as the metadata's `key`, such as `jwks_uri`.
    pub fn set_endpoint(&self, key: &str, url: &str) {
        self.with(|shared| {
            shared.endpoints.insert(key.to_owned(), url.to_owned());
        });
    }

    /// The ID token the next code exchange or granted device poll issues.
    pub fn set_token(&self, spec: TokenSpec) {
        self.with(|shared| shared.token = spec);
    }

    /// Replaces the signing key with a new one under a new `kid`, giving that `kid`.
    pub fn rotate_key(&self) -> String {
        self.with(|shared| {
            let kid = format!("key-{}", shared.next_kid);
            shared.next_kid += 1;
            shared.key = Key::generate(&kid);
            kid
        })
    }

    /// Makes every answer wait five seconds first, or answer at once again.
    pub fn stall(&self, stalled: bool) {
        self.with(|shared| shared.stall = stalled);
    }

    /// Pads the metadata and the JWKS beyond a megabyte, or stops padding them.
    pub fn oversize(&self, oversized: bool) {
        self.with(|shared| shared.oversize = oversized);
    }

    /// Answers the next device poll with `slow_down`.
    pub fn slow_down(&self) {
        self.with(|shared| shared.slow_down = true);
    }

    /// Grants every pending device grant.
    pub fn approve_devices(&self) {
        self.with(|shared| {
            for state in shared.devices.values_mut() {
                if *state == Device::Pending {
                    *state = Device::Approved;
                }
            }
        });
    }

    /// Denies every pending device grant.
    pub fn deny_devices(&self) {
        self.with(|shared| {
            for state in shared.devices.values_mut() {
                if *state == Device::Pending {
                    *state = Device::Denied;
                }
            }
        });
    }

    /// How many times the JWKS was read.
    #[must_use]
    pub fn jwks_reads(&self) -> usize {
        self.with(|shared| shared.jwks_reads)
    }

    /// How many requests the token endpoint received.
    #[must_use]
    pub fn token_requests(&self) -> usize {
        self.with(|shared| shared.token_requests)
    }

    /// The query of each request the authorise endpoint received.
    #[must_use]
    pub fn authorise_requests(&self) -> Vec<HashMap<String, String>> {
        self.with(|shared| shared.authorise_requests.clone())
    }

    /// The form of each request the device authorisation endpoint received.
    #[must_use]
    pub fn device_requests(&self) -> Vec<HashMap<String, String>> {
        self.with(|shared| shared.device_requests.clone())
    }

    /// `claims` signed with the current key, as the issuer signs its ID tokens.
    #[must_use]
    pub fn sign(&self, claims: &Value) -> String {
        self.sign_as(claims, Signing::Current)
    }

    /// `claims` signed as `signing` says.
    ///
    /// # Panics
    ///
    /// When the key cannot sign.
    #[must_use]
    pub fn sign_as(&self, claims: &Value, signing: Signing) -> String {
        self.with(|shared| sign(&shared.key, claims, signing))
    }

    /// The claims of the ID token `spec` gives, with the request's `nonce`.
    #[must_use]
    pub fn claims_of(&self, spec: &TokenSpec, nonce: Option<&str>) -> Value {
        self.with(|shared| claims(shared, spec, nonce))
    }
}

/// The claims of `spec` at `shared`'s time, with `nonce` unless `spec` overrides it.
fn claims(shared: &Shared, spec: &TokenSpec, nonce: Option<&str>) -> Value {
    let now = shared
        .now
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    let mut claims = spec.claims.clone();
    claims.insert(
        "iss".to_owned(),
        Value::String(spec.iss.clone().unwrap_or_else(|| shared.issuer.clone())),
    );
    claims.insert(
        "aud".to_owned(),
        spec.aud
            .clone()
            .unwrap_or_else(|| Value::String(CLIENT_ID.to_owned())),
    );
    claims.insert("sub".to_owned(), Value::String(spec.sub.clone()));
    claims.insert("iat".to_owned(), json!(now));
    claims.insert("exp".to_owned(), json!(spec.exp.unwrap_or(now + 300)));
    if let Some(azp) = &spec.azp {
        claims.insert("azp".to_owned(), Value::String(azp.clone()));
    }
    let nonce = match &spec.nonce {
        Some(given) => given.clone(),
        None => nonce.map(str::to_owned),
    };
    if let Some(nonce) = nonce {
        claims.insert("nonce".to_owned(), Value::String(nonce));
    }
    Value::Object(claims)
}

/// `claims` signed with `key` as `signing` says.
fn sign(key: &Key, claims: &Value, signing: Signing) -> String {
    let mut header = Header::new(Algorithm::ES256);
    header.kid = Some(key.kid.clone());
    match signing {
        Signing::Current => {
            jsonwebtoken::encode(&header, claims, &EncodingKey::from_ec_der(&key.pkcs8))
                .expect("the key signs")
        }
        Signing::ForeignKey => jsonwebtoken::encode(
            &header,
            claims,
            &EncodingKey::from_ec_der(&Key::generate(&key.kid).pkcs8),
        )
        .expect("the key signs"),
        Signing::Hs256 => {
            let mut header = Header::new(Algorithm::HS256);
            header.kid = Some(key.kid.clone());
            let secret = format!("{}{}", key.x, key.y);
            jsonwebtoken::encode(
                &header,
                claims,
                &EncodingKey::from_secret(secret.as_bytes()),
            )
            .expect("the secret signs")
        }
        Signing::None => {
            let header = URL_SAFE_NO_PAD
                .encode(json!({"alg": "none", "kid": key.kid, "typ": "JWT"}).to_string());
            let payload = URL_SAFE_NO_PAD.encode(claims.to_string());
            format!("{header}.{payload}.")
        }
        Signing::MismatchedAlg => {
            let signed =
                jsonwebtoken::encode(&header, claims, &EncodingKey::from_ec_der(&key.pkcs8))
                    .expect("the key signs");
            let mut parts = signed.splitn(3, '.');
            let _ = parts.next();
            let payload = parts.next().unwrap_or_default();
            let signature = parts.next().unwrap_or_default();
            let header = URL_SAFE_NO_PAD
                .encode(json!({"alg": "RS256", "kid": key.kid, "typ": "JWT"}).to_string());
            format!("{header}.{payload}.{signature}")
        }
    }
}

type Served = State<Arc<Mutex<Shared>>>;

/// Waits five seconds first when the fake stalls.
async fn stall_if(shared: &Arc<Mutex<Shared>>) {
    let stalled = shared.lock().map(|shared| shared.stall).unwrap_or(false);
    if stalled {
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

fn answer(status: StatusCode, body: &Value) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "application/json")],
        body.to_string(),
    )
        .into_response()
}

/// A JSON body padded past a megabyte.
fn padded(mut body: Value) -> Value {
    if let Value::Object(map) = &mut body {
        map.insert("padding".to_owned(), Value::String("x".repeat(1 << 20)));
    }
    body
}

async fn metadata(State(shared): Served) -> Response {
    stall_if(&shared).await;
    let Ok(shared) = shared.lock() else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let base = &shared.issuer;
    let mut body = json!({
        "issuer": shared.metadata_issuer.clone().unwrap_or_else(|| base.clone()),
        "authorization_endpoint": format!("{base}/authorize"),
        "token_endpoint": format!("{base}/token"),
        "jwks_uri": format!("{base}/jwks"),
        "response_types_supported": ["code"],
        "subject_types_supported": ["public"],
        "id_token_signing_alg_values_supported": ["ES256"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": match shared.auth {
            ClientAuth::Public => json!(["none"]),
            ClientAuth::Basic => json!(["client_secret_basic", "client_secret_post"]),
            ClientAuth::Post => json!(["client_secret_post"]),
        },
    });
    if shared.device_grant
        && let Value::Object(map) = &mut body
    {
        map.insert(
            "device_authorization_endpoint".to_owned(),
            Value::String(format!("{base}/device")),
        );
    }
    if let Value::Object(map) = &mut body {
        for (key, url) in &shared.endpoints {
            map.insert(key.clone(), Value::String(url.clone()));
        }
    }
    if shared.oversize {
        body = padded(body);
    }
    answer(StatusCode::OK, &body)
}

async fn jwks(State(shared): Served) -> Response {
    stall_if(&shared).await;
    let Ok(mut shared) = shared.lock() else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    shared.jwks_reads += 1;
    let mut body = json!({
        "keys": [
            shared.key.jwk(),
            {"kty": "oct", "kid": "symmetric", "k": "c2VjcmV0"},
            {"kty": "RSA", "use": "enc", "kid": "encryption", "n": "AQAB", "e": "AQAB"},
        ],
    });
    if shared.oversize {
        body = padded(body);
    }
    answer(StatusCode::OK, &body)
}

async fn authorise(
    State(shared): Served,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let Ok(mut shared) = shared.lock() else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    shared.authorise_requests.push(query.clone());
    let (Some(redirect_uri), Some(state), Some(challenge)) = (
        query.get("redirect_uri"),
        query.get("state"),
        query.get("code_challenge"),
    ) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if query.get("client_id").map(String::as_str) != Some(CLIENT_ID)
        || query.get("code_challenge_method").map(String::as_str) != Some("S256")
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    shared.serial += 1;
    let code = format!("code-{}", shared.serial);
    shared.codes.insert(
        code.clone(),
        Code {
            redirect_uri: redirect_uri.clone(),
            challenge: challenge.clone(),
            nonce: query.get("nonce").cloned(),
        },
    );
    let separator = if redirect_uri.contains('?') { '&' } else { '?' };
    let location = format!(
        "{redirect_uri}{separator}code={code}&state={}",
        percent(state)
    );
    (StatusCode::FOUND, [(header::LOCATION, location)]).into_response()
}

/// `text` percent-encoded for a query value.
fn percent(text: &str) -> String {
    text.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                char::from(byte).to_string()
            }
            other => format!("%{other:02X}"),
        })
        .collect()
}

/// Whether the request authenticates the plane's client as `shared.auth` says.
fn authenticated(shared: &Shared, headers: &HeaderMap, form: &HashMap<String, String>) -> bool {
    let basic = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Basic "))
        .and_then(|encoded| STANDARD.decode(encoded).ok())
        .and_then(|decoded| String::from_utf8(decoded).ok());
    match shared.auth {
        ClientAuth::Public => {
            basic.is_none()
                && form.get("client_id").map(String::as_str) == Some(CLIENT_ID)
                && !form.contains_key("client_secret")
        }
        ClientAuth::Basic => basic.as_deref() == Some(&format!("{CLIENT_ID}:{CLIENT_SECRET}")),
        ClientAuth::Post => {
            basic.is_none()
                && form.get("client_id").map(String::as_str) == Some(CLIENT_ID)
                && form.get("client_secret").map(String::as_str) == Some(CLIENT_SECRET)
        }
    }
}

fn error(code: &str) -> Response {
    answer(StatusCode::BAD_REQUEST, &json!({"error": code}))
}

async fn token(
    State(shared): Served,
    headers: HeaderMap,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    stall_if(&shared).await;
    let Ok(mut shared) = shared.lock() else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    shared.token_requests += 1;
    if !authenticated(&shared, &headers, &form) {
        return answer(
            StatusCode::UNAUTHORIZED,
            &json!({"error": "invalid_client"}),
        );
    }
    let nonce = match form.get("grant_type").map(String::as_str) {
        Some("authorization_code") => {
            let Some(code) = form.get("code").and_then(|code| shared.codes.remove(code)) else {
                return error("invalid_grant");
            };
            let verifier = form.get("code_verifier").cloned().unwrap_or_default();
            let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
            if challenge != code.challenge || form.get("redirect_uri") != Some(&code.redirect_uri) {
                return error("invalid_grant");
            }
            code.nonce
        }
        Some("urn:ietf:params:oauth:grant-type:device_code") => {
            if std::mem::take(&mut shared.slow_down) {
                return error("slow_down");
            }
            let Some(device_code) = form.get("device_code") else {
                return error("invalid_request");
            };
            match shared.devices.get(device_code).copied() {
                Some(Device::Pending) => return error("authorization_pending"),
                Some(Device::Denied) => return error("access_denied"),
                Some(Device::Approved) => {
                    shared.devices.insert(device_code.clone(), Device::Spent);
                    None
                }
                Some(Device::Spent) | None => return error("expired_token"),
            }
        }
        _ => return error("unsupported_grant_type"),
    };
    let spec = shared.token.clone();
    let claims = claims(&shared, &spec, nonce.as_deref());
    let id_token = sign(&shared.key, &claims, Signing::Current);
    answer(
        StatusCode::OK,
        &json!({
            "access_token": "fake-access-token",
            "token_type": "Bearer",
            "expires_in": 300,
            "id_token": id_token,
        }),
    )
}

async fn device(
    State(shared): Served,
    headers: HeaderMap,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let Ok(mut shared) = shared.lock() else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    shared.device_requests.push(form.clone());
    if !authenticated(&shared, &headers, &form) {
        return answer(
            StatusCode::UNAUTHORIZED,
            &json!({"error": "invalid_client"}),
        );
    }
    shared.serial += 1;
    let device_code = format!("device-{}", shared.serial);
    shared.devices.insert(device_code.clone(), Device::Pending);
    let verification = format!("{}/device", shared.issuer);
    answer(
        StatusCode::OK,
        &json!({
            "device_code": device_code,
            "user_code": USER_CODE,
            "verification_uri": verification,
            "expires_in": 600,
            "interval": 5,
        }),
    )
}
