//! The plane's installation, sign-in and administration settings in `mintswarm.yaml`:
//! `installation` (the public origin, each App role's webhook URL, the config repository, the
//! ownership policy `installation.ownership` and the admin window length
//! `installation.admin_window`),
//! `providers` (the login providers with their admission rules or claim rules and session
//! limits) and
//! `bootstrap_operators`. [`load_plane_config`](crate::load_plane_config) reads them through
//! [`installation_sections`] once `listen` and `projects` are known.
//!
//! [`WEBHOOK_PATH`] and [`WEBHOOK_ROLES`] are the webhook receiver's paths, which both the
//! receiver and the derived webhook URLs take from here.

use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use mintswarm_domain::auth::{
    AcceptancePolicy, DEFAULT_ADMIN_WINDOW, OwnershipChanges, SecretRef, SessionLimits,
};
use mintswarm_domain::ids::{GitHubUserId, ProviderId};
use mintswarm_domain::project::{AppRole, Location, ProjectRecord};
use mintswarm_domain::tracker::RepoRole;
use serde_json::{Map, Value};

use crate::homes::{DocumentKind, INSTALLATION_FILE, check_homes};
use crate::record::{mapping, only_keys, owner_and_name, sequence};
use crate::{Error, HomeError, Path, parse_yaml};

/// The path the webhook receiver serves under; each App role's own path is this followed by `/`
/// and the role's segment in [`WEBHOOK_ROLES`].
pub const WEBHOOK_PATH: &str = "/github/webhook";

/// Each App role and its webhook receiver path segment, which is also its key under
/// `installation.webhook_url`: the sign-in App is `envoy` here. [`APP_ROLE_SUFFIXES`] gives each
/// role's `apps` key and App name suffix instead; each list serves its own purpose.
///
/// [`APP_ROLE_SUFFIXES`]: crate::APP_ROLE_SUFFIXES
pub const WEBHOOK_ROLES: [(AppRole, &str); 3] = [
    (AppRole::Bee, "bee"),
    (AppRole::Keeper, "keeper"),
    (AppRole::SignIn, "envoy"),
];

/// Where the instructions for forwarding GitHub webhooks to a local plane are, as the start-up
/// warning names them.
pub const FORWARDING_INSTRUCTIONS: &str =
    "docs/architecture/authentication.md#forwarding-github-webhooks-to-a-local-plane";

/// The webhook receiver's path for `role`: [`WEBHOOK_PATH`] followed by `/` and the role's
/// segment in [`WEBHOOK_ROLES`].
pub fn webhook_path(role: AppRole) -> String {
    format!("{WEBHOOK_PATH}/{}", webhook_segment(role))
}

/// The segment of `role` in [`WEBHOOK_ROLES`].
fn webhook_segment(role: AppRole) -> &'static str {
    WEBHOOK_ROLES
        .iter()
        .find(|(known, _)| *known == role)
        .map_or("", |(_, segment)| segment)
}

/// `installation`: how the plane is reached and which served repository administers it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallationSettings {
    /// `installation.public_origin`: the plane's external origin, scheme, host and port with no
    /// path, from which browser redirects and the derived webhook URLs are built. A local plane,
    /// one whose `listen` is a loopback address, defaults it to `http://<listen>`.
    pub public_origin: String,
    /// The URL GitHub posts each App role's webhooks to: the role's
    /// `installation.webhook_url` entry exactly as given, or else [`Self::public_origin`]
    /// followed by [`webhook_path`] when the origin is not a loopback address. A role is absent
    /// when it has neither.
    pub webhook_urls: BTreeMap<AppRole, String>,
    /// `installation.config_repository`: the served repository, as `owner/name`, whose owners
    /// administer the plane; the one served repository when there is exactly one, and `None`
    /// when there are none.
    pub config_repository: Option<String>,
    /// `installation.ownership`: the ownership policy the operator recorded, `None` when the
    /// block is absent or null. Checked at load; the accepted-state recompute reads its policy.
    pub ownership: Option<OwnershipSettings>,
    /// `installation.admin_window`: how long an admin window stays open, whole seconds above 0,
    /// [`DEFAULT_ADMIN_WINDOW`] (2 hours) when absent; read by the `AuthService` and the
    /// availability loader.
    pub admin_window: Duration,
}

/// `installation.ownership`: which changes move an accepted state forward, with the branch rules
/// the operator stated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OwnershipSettings {
    /// `changes` (`github`, the default, or `reviewed`) and, only under `reviewed`,
    /// `bypass_by_owner` (false when absent).
    pub policy: AcceptancePolicy,
    /// `stated.default_branch`: the branch rules the operator stated for the default branch.
    pub default_branch: Option<StatedRules>,
    /// `stated.settings_branch`: the branch rules the operator stated for a separate settings
    /// branch.
    pub settings_branch: Option<StatedRules>,
}

/// The branch rules an operator stated for one branch under `installation.ownership.stated`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatedRules {
    /// `code_owner_review`: whether the branch requires a code owner's review.
    pub code_owner_review: bool,
    /// `dismiss_stale_approvals`: whether a new push dismisses earlier approvals.
    pub dismiss_stale_approvals: bool,
}

impl InstallationSettings {
    /// The webhook URL of `role`, if it has one.
    pub fn webhook_url(&self, role: AppRole) -> Option<&str> {
        self.webhook_urls.get(&role).map(String::as_str)
    }

    /// Whether browsers drop the `Secure` cookies the HTTP edge sets on
    /// [`Self::public_origin`]: true exactly when the origin is `http` and its host is not a
    /// loopback address. Web sign-in cannot work on such an origin.
    #[must_use]
    pub fn drops_secure_cookies(&self) -> bool {
        self.public_origin.starts_with("http://")
            && !is_loopback_host(origin_host(&self.public_origin))
    }

    /// Why web sign-in cannot work on a public origin on which [`Self::drops_secure_cookies`]
    /// holds: the start route's refusal and [`Self::insecure_origin_warning`] both say it.
    pub const INSECURE_ORIGIN: &'static str = "is plain http on a host that is not a loopback address, where browsers drop the sign-in cookies; web sign-in needs https there";

    /// The one-line start-up warning for a public origin on which
    /// [`Self::drops_secure_cookies`] holds: it names `installation.public_origin` and says that
    /// web sign-in needs `https` there. `None` otherwise.
    #[must_use]
    pub fn insecure_origin_warning(&self) -> Option<String> {
        self.drops_secure_cookies().then(|| {
            format!(
                "installation.public_origin {} {}",
                self.public_origin,
                Self::INSECURE_ORIGIN
            )
        })
    }

    /// The one-line start-up warning for a loopback public origin that leaves at least one App
    /// role without a webhook URL: it names `installation.webhook_url`, those roles and
    /// [`FORWARDING_INSTRUCTIONS`]. `None` otherwise.
    pub fn webhook_warning(&self) -> Option<String> {
        if !is_loopback_host(origin_host(&self.public_origin)) {
            return None;
        }
        let missing: Vec<&str> = WEBHOOK_ROLES
            .iter()
            .filter(|(role, _)| !self.webhook_urls.contains_key(role))
            .map(|(_, segment)| *segment)
            .collect();
        if missing.is_empty() {
            return None;
        }
        Some(format!(
            "no installation.webhook_url for {} on a loopback public origin; see {FORWARDING_INSTRUCTIONS}",
            missing.join(", ")
        ))
    }
}

/// The store namespace that the installation document's oidc providers may name as their
/// `client_secret`: [`read_installation`] refuses any other entry.
///
/// The operator stores here only client secrets meant for the installation document's
/// providers, which the config repository's owners may use. It never holds those of the server
/// config's own oidc providers, which name entries outside it.
pub const SETTINGS_CLIENT_SECRET_PREFIX: &str = "oidc-clients/";

/// Whether `name` may be an installation document oidc provider's `client_secret`: it starts
/// with [`SETTINGS_CLIENT_SECRET_PREFIX`] and has at least one character after it.
#[must_use]
pub fn settings_client_secret(name: &SecretRef) -> bool {
    name.0
        .strip_prefix(SETTINGS_CLIENT_SECRET_PREFIX)
        .is_some_and(|rest| !rest.is_empty())
}

/// What `installation.yaml` holds, read by [`read_installation`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallationContent {
    /// `providers`: further login providers by id, in the grammar of `providers` in
    /// `mintswarm.yaml`, except that an oidc entry's `client_secret` must name an entry under
    /// [`SETTINGS_CLIENT_SECRET_PREFIX`] and no entry is a proxy provider; empty when absent.
    pub providers: BTreeMap<ProviderId, ProviderSettings>,
}

/// Reads `text`, an `installation.yaml` found at `found`, against `home`, the config
/// repository's settings location ([`PlaneConfig::config_settings_location`]), `None` when the
/// plane has no config repository.
///
/// The document is refused at its root unless `home` is the location it was found at: the same
/// host, the same repository ignoring ASCII case, the same ref and the same path. The message
/// names `found` and its home. Then the text is parsed, a null document reading as an empty
/// mapping, checked against the home table, a misplaced or unknown key being refused at the key,
/// and its `providers` parsed as `mintswarm.yaml`'s are, except that `kind: proxy` is refused at
/// `providers.<id>.kind`, since trusted proxy addresses are the host's setting, and an oidc
/// entry's `client_secret` must name an entry under [`SETTINGS_CLIENT_SECRET_PREFIX`]: the first
/// that does not is refused at `providers.<id>.client_secret`, with a message that never holds
/// the name.
///
/// [`PlaneConfig::config_settings_location`]: crate::PlaneConfig::config_settings_location
pub fn read_installation(
    text: &str,
    found: &Location,
    home: Option<&Location>,
) -> Result<InstallationContent, Error> {
    let root = Path::root();
    if !home.is_some_and(|home| same_location(home, found)) {
        let home_text = home.map_or_else(
            || "the plane has no config repository".to_owned(),
            |home| format!("that is {}", location_text(home)),
        );
        return Err(Error::schema(
            &root,
            format!(
                "{INSTALLATION_FILE} found at {}: its home is {INSTALLATION_FILE} at the config repository's settings location, and {home_text}",
                location_text(found),
            ),
        ));
    }
    let value = match parse_yaml(text)? {
        Value::Null => Value::Object(Map::new()),
        value => value,
    };
    check_homes(&value, DocumentKind::Installation).map_err(|error| match error {
        HomeError::Schema(error) => error,
        HomeError::Misplaced { ref key, .. } | HomeError::Record { ref key, .. } => {
            Error::schema(&key_path(key), error.to_string())
        }
        HomeError::UnmappedApp { .. } => Error::schema(&root, error.to_string()),
    })?;
    let providers = match value.get("providers") {
        None | Some(Value::Null) => BTreeMap::new(),
        Some(value) => providers(value, &root.key("providers"), ProvidersHome::Installation)?,
    };
    for (id, provider) in &providers {
        if let ProviderKind::Oidc(OidcSettings {
            client_secret: Some(name),
            ..
        }) = &provider.kind
            && !settings_client_secret(name)
        {
            return Err(Error::schema(
                &root.key("providers").key(&id.0).key("client_secret"),
                format!(
                    "must name an entry under {SETTINGS_CLIENT_SECRET_PREFIX} in the store of secrets"
                ),
            ));
        }
    }
    Ok(InstallationContent { providers })
}

/// Whether `a` and `b` are the same location: the same host, the same repository ignoring ASCII
/// case, the same ref and the same path.
fn same_location(a: &Location, b: &Location) -> bool {
    a.host == b.host
        && a.repository.eq_ignore_ascii_case(&b.repository)
        && a.git_ref == b.git_ref
        && a.path == b.path
}

/// `location` as messages name it: host, repository, ref and path.
fn location_text(location: &Location) -> String {
    let path = if location.path.is_empty() {
        "the root"
    } else {
        location.path.as_str()
    };
    format!(
        "{} {} at ref {}, path {path}",
        location.host.name(),
        location.repository,
        location.git_ref,
    )
}

/// The `.`-separated key path `key` as an error path.
fn key_path(key: &str) -> Path {
    key.split('.').fold(Path::root(), |path, key| path.key(key))
}

/// One `providers` entry: a login provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderSettings {
    /// `kind` and what that kind takes.
    pub kind: ProviderKind,
    /// `session_limits`, with [`SessionLimits::default`]'s value for each limit absent.
    pub session_limits: SessionLimits,
}

/// A login provider's kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderKind {
    /// `github`: sign-in with a GitHub account, under its admission rule.
    GitHub(GitHubAdmission),
    /// `oidc`: sign-in at an OpenID Connect issuer, under its claim rule.
    Oidc(OidcSettings),
    /// `token`: sign-in with a token.
    Token,
    /// `proxy`: sign-in in a browser from a header that trusted proxies set. Only
    /// `mintswarm.yaml` defines one; the installation document refuses it.
    Proxy(ProxySettings),
}

/// The header names a proxy provider refuses: the headers the plane reads itself, and the
/// forwarding headers, which carry a client-address assertion that proxies append to rather
/// than a person's identity.
const REFUSED_PROXY_HEADERS: [&str; 10] = [
    "authorization",
    "cookie",
    "host",
    "origin",
    "content-type",
    "x-mintswarm-client",
    "x-mintswarm-csrf",
    "forwarded",
    "x-forwarded-for",
    "x-real-ip",
];

/// The prefix of the internal metadata a proxy provider's trusted value is passed on under; a
/// proxy provider's header never starts with it.
pub const PROXY_METADATA_PREFIX: &str = "x-mintswarm-proxy-";

/// What a proxy provider takes: the header its trusted proxies set, and their addresses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxySettings {
    /// `header`: the header name, lowercased, a gRPC text metadata key.
    pub header: String,
    /// `trusted_proxies`: the addresses and ranges the header is read from, never empty.
    pub trusted_proxies: Vec<TrustedProxy>,
}

impl ProxySettings {
    /// Whether `peer` is a trusted proxy address; an IPv4-mapped IPv6 address counts as its
    /// IPv4 address.
    #[must_use]
    pub fn trusts(&self, peer: IpAddr) -> bool {
        let peer = peer.to_canonical();
        self.trusted_proxies
            .iter()
            .any(|proxy| proxy.contains(peer))
    }

    /// The one value rule: the subject the header's `values` give for a request from `peer`.
    ///
    /// It is the value only when `peer` is present and trusted, there is exactly one value, the
    /// value is non-empty, every byte is visible ASCII or a space (0x20 to 0x7E), and neither
    /// the first nor the last byte is a space. Otherwise it is nothing, as if the header were
    /// absent. Every such value is one gRPC text metadata can carry.
    #[must_use]
    pub fn subject(&self, peer: Option<IpAddr>, values: &[&[u8]]) -> Option<String> {
        if !peer.is_some_and(|peer| self.trusts(peer)) {
            return None;
        }
        let [value] = values else {
            return None;
        };
        let (first, last) = (value.first()?, value.last()?);
        if *first == b' ' || *last == b' ' || !value.iter().all(|byte| (0x20..=0x7e).contains(byte))
        {
            return None;
        }
        String::from_utf8(value.to_vec()).ok()
    }
}

/// A trusted proxy address: an address and a prefix length, a bare address being a full-length
/// prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrustedProxy {
    /// The range's address, IPv4-mapped IPv6 ranges kept as IPv4.
    pub address: IpAddr,
    /// The prefix length, at most 32 for IPv4 and 128 for IPv6.
    pub prefix: u8,
}

impl TrustedProxy {
    /// `text`, an IP address or a CIDR range such as `172.30.87.0/24` or `fd00::/8`, or `None`
    /// when it is neither.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let (address, prefix) = match text.split_once('/') {
            Some((address, prefix)) => {
                if prefix.is_empty() || !prefix.bytes().all(|byte| byte.is_ascii_digit()) {
                    return None;
                }
                (
                    address.parse::<IpAddr>().ok()?,
                    Some(prefix.parse::<u8>().ok()?),
                )
            }
            None => (text.parse::<IpAddr>().ok()?, None),
        };
        let width = if address.is_ipv4() { 32 } else { 128 };
        let prefix = prefix.unwrap_or(width);
        if prefix > width {
            return None;
        }
        // An IPv4-mapped range whose prefix covers the mapping is the IPv4 range it maps.
        match address {
            IpAddr::V6(v6) if prefix >= 96 => match v6.to_ipv4_mapped() {
                Some(v4) => Some(Self {
                    address: IpAddr::V4(v4),
                    prefix: prefix - 96,
                }),
                None => Some(Self { address, prefix }),
            },
            _ => Some(Self { address, prefix }),
        }
    }

    /// Whether the range holds `peer`, an address already canonical.
    #[must_use]
    pub fn contains(&self, peer: IpAddr) -> bool {
        match (self.address, peer) {
            (IpAddr::V4(range), IpAddr::V4(peer)) => {
                let mask = u32::MAX
                    .checked_shl(32 - u32::from(self.prefix))
                    .unwrap_or(0);
                u32::from(range) & mask == u32::from(peer) & mask
            }
            (IpAddr::V6(range), IpAddr::V6(peer)) => {
                let mask = u128::MAX
                    .checked_shl(128 - u32::from(self.prefix))
                    .unwrap_or(0);
                u128::from(range) & mask == u128::from(peer) & mask
            }
            _ => false,
        }
    }
}

/// What an oidc provider takes: its issuer, its client at that issuer and its claim rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OidcSettings {
    /// `issuer`: the issuer identifier, an `https` URL, or `http` on a loopback host, with no
    /// user info, query or fragment, kept exactly as written. The issuer's metadata must name
    /// the same text byte for byte.
    pub issuer: String,
    /// `client_id`: the plane's client id at the issuer.
    pub client_id: String,
    /// `client_secret`: the entry in the store of secrets that holds the plane's client secret;
    /// absent for a public client.
    pub client_secret: Option<SecretRef>,
    /// `scopes`: the scopes asked for beside `openid`; empty when absent.
    pub scopes: Vec<String>,
    /// `admission.claims`: who may sign in.
    pub admission: ClaimRule,
}

/// An oidc provider's claim rule, its `admission.claims`: a mapping of ID token claim names to
/// the values that admit. A claim admits when its string value, or any string element of its
/// array value, is listed; any one listed claim admits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimRule {
    /// Each claim name with its accepted values, none empty.
    pub claims: BTreeMap<String, Vec<String>>,
}

impl ClaimRule {
    /// Whether the ID token claims `claims` meet the rule.
    #[must_use]
    pub fn admits(&self, claims: &Map<String, Value>) -> bool {
        self.claims.iter().any(|(name, accepted)| {
            let listed = |value: &Value| {
                value
                    .as_str()
                    .is_some_and(|text| accepted.iter().any(|one| one == text))
            };
            match claims.get(name) {
                Some(Value::Array(values)) => values.iter().any(listed),
                Some(value) => listed(value),
                None => false,
            }
        })
    }
}

/// A github provider's `admission`: who may sign in through it. At least one rule is given;
/// how they combine is the provider's own evaluation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubAdmission {
    /// `organisations`: the organisations whose members may sign in; empty when absent.
    pub organisations: Vec<String>,
    /// `logins`: the GitHub logins that may sign in; empty when absent.
    pub logins: Vec<String>,
    /// `role`: the least role on a served repository that admits, write or higher.
    pub role: Option<RepoRole>,
}

/// One `bootstrap_operators` entry: a person who may administer the plane before the config
/// repository's owners do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BootstrapOperator {
    /// `github:<user id>`: a GitHub account by its numeric id.
    GitHub(GitHubUserId),
    /// `token:<name>`: a token provider's token by its name.
    Token(String),
    /// `oidc:<issuer>#<subject>`: an OIDC subject of an issuer.
    Oidc {
        /// The issuer, an `http` or `https` URL.
        issuer: String,
        /// The subject, everything after the first `#`.
        subject: String,
    },
}

/// The three sections this module reads.
pub(crate) struct Sections {
    pub(crate) installation: InstallationSettings,
    pub(crate) providers: BTreeMap<ProviderId, ProviderSettings>,
    pub(crate) bootstrap_operators: Vec<BootstrapOperator>,
}

/// `installation`, `providers` and `bootstrap_operators` of the document `map`, for a plane
/// listening on `listen` and serving `projects`.
pub(crate) fn installation_sections(
    map: &Map<String, Value>,
    listen: SocketAddr,
    projects: &[ProjectRecord],
) -> Result<Sections, Error> {
    let root = Path::root();
    let empty = Map::new();
    let installation_path = root.key("installation");
    let installation_map = match map.get("installation") {
        None | Some(Value::Null) => &empty,
        Some(value) => mapping(value, &installation_path)?,
    };
    let providers = match map.get("providers") {
        None | Some(Value::Null) => BTreeMap::new(),
        Some(value) => providers(value, &root.key("providers"), ProvidersHome::Plane)?,
    };
    let bootstrap_operators = match map.get("bootstrap_operators") {
        None | Some(Value::Null) => Vec::new(),
        Some(value) => bootstrap_operators(value, &root.key("bootstrap_operators"))?,
    };
    Ok(Sections {
        installation: installation(installation_map, &installation_path, listen, projects)?,
        providers,
        bootstrap_operators,
    })
}

/// The `installation` mapping `map` at `path`.
fn installation(
    map: &Map<String, Value>,
    path: &Path,
    listen: SocketAddr,
    projects: &[ProjectRecord],
) -> Result<InstallationSettings, Error> {
    only_keys(
        map,
        path,
        &[
            "public_origin",
            "webhook_url",
            "config_repository",
            "ownership",
            "admin_window",
        ],
    )?;
    let origin_path = path.key("public_origin");
    let public_origin = match map.get("public_origin") {
        None | Some(Value::Null) if listen.ip().is_loopback() => format!("http://{listen}"),
        None | Some(Value::Null) => {
            return Err(Error::schema(
                &origin_path,
                "is missing: a plane whose listen address is not a loopback address needs it",
            ));
        }
        Some(value) => origin(value, &origin_path)?,
    };
    let url_path = path.key("webhook_url");
    let mut webhook_urls = match map.get("webhook_url") {
        None | Some(Value::Null) => BTreeMap::new(),
        Some(value) => webhook_urls(value, &url_path)?,
    };
    if !is_loopback_host(origin_host(&public_origin)) {
        for (role, _) in WEBHOOK_ROLES {
            webhook_urls
                .entry(role)
                .or_insert_with(|| format!("{public_origin}{}", webhook_path(role)));
        }
    }
    let config_repository = config_repository(
        map.get("config_repository"),
        &path.key("config_repository"),
        projects,
    )?;
    let ownership = match map.get("ownership") {
        None | Some(Value::Null) => None,
        Some(value) => Some(ownership(value, &path.key("ownership"))?),
    };
    let admin_window = match map.get("admin_window") {
        None | Some(Value::Null) => DEFAULT_ADMIN_WINDOW,
        Some(value) => whole_seconds(value, &path.key("admin_window"))?,
    };
    Ok(InstallationSettings {
        public_origin,
        webhook_urls,
        config_repository,
        ownership,
        admin_window,
    })
}

/// `installation.ownership` at `path`: `changes`, `bypass_by_owner` only under `reviewed`, and
/// `stated` per branch.
fn ownership(value: &Value, path: &Path) -> Result<OwnershipSettings, Error> {
    let map = mapping(value, path)?;
    only_keys(map, path, &["changes", "bypass_by_owner", "stated"])?;
    let changes = match map.get("changes") {
        None | Some(Value::Null) => OwnershipChanges::Github,
        Some(Value::String(text)) if text == "github" => OwnershipChanges::Github,
        Some(Value::String(text)) if text == "reviewed" => OwnershipChanges::Reviewed,
        Some(_) => {
            return Err(Error::schema(
                &path.key("changes"),
                "must be github or reviewed",
            ));
        }
    };
    let bypass_path = path.key("bypass_by_owner");
    let bypass_by_owner = match map.get("bypass_by_owner") {
        None => false,
        Some(_) if changes != OwnershipChanges::Reviewed => {
            return Err(Error::schema(
                &bypass_path,
                "is allowed only under changes: reviewed",
            ));
        }
        Some(value) => boolean(value, &bypass_path)?,
    };
    let (default_branch, settings_branch) = match map.get("stated") {
        None | Some(Value::Null) => (None, None),
        Some(value) => {
            let stated_path = path.key("stated");
            let stated = mapping(value, &stated_path)?;
            only_keys(stated, &stated_path, &["default_branch", "settings_branch"])?;
            let rules = |key: &str| -> Result<Option<StatedRules>, Error> {
                match stated.get(key) {
                    None | Some(Value::Null) => Ok(None),
                    Some(value) => stated_rules(value, &stated_path.key(key)).map(Some),
                }
            };
            (rules("default_branch")?, rules("settings_branch")?)
        }
    };
    Ok(OwnershipSettings {
        policy: AcceptancePolicy {
            changes,
            bypass_by_owner,
        },
        default_branch,
        settings_branch,
    })
}

/// One branch's stated rules at `path`: `code_owner_review` and `dismiss_stale_approvals`, both
/// required booleans.
fn stated_rules(value: &Value, path: &Path) -> Result<StatedRules, Error> {
    let map = mapping(value, path)?;
    only_keys(map, path, &["code_owner_review", "dismiss_stale_approvals"])?;
    let rule = |key: &str| -> Result<bool, Error> {
        let rule_path = path.key(key);
        let value = map
            .get(key)
            .ok_or_else(|| Error::schema(&rule_path, "is missing"))?;
        boolean(value, &rule_path)
    };
    Ok(StatedRules {
        code_owner_review: rule("code_owner_review")?,
        dismiss_stale_approvals: rule("dismiss_stale_approvals")?,
    })
}

/// A boolean at `path`.
fn boolean(value: &Value, path: &Path) -> Result<bool, Error> {
    value
        .as_bool()
        .ok_or_else(|| Error::schema(path, "must be true or false"))
}

/// Whole seconds above 0 at `path`.
fn whole_seconds(value: &Value, path: &Path) -> Result<Duration, Error> {
    value
        .as_u64()
        .filter(|&seconds| seconds > 0)
        .map(Duration::from_secs)
        .ok_or_else(|| Error::schema(path, "must be whole seconds above 0"))
}

/// `installation.public_origin` at `path`: an `http` or `https` origin, a lone trailing `/`
/// trimmed.
fn origin(value: &Value, path: &Path) -> Result<String, Error> {
    const MESSAGE: &str = "must be an http or https origin: scheme, host and optional port, with no user info, path, query or fragment";
    let Value::String(text) = value else {
        return Err(Error::schema(path, MESSAGE));
    };
    let trimmed = text.strip_suffix('/').unwrap_or(text);
    match split_url(trimmed) {
        Some((_, "")) => Ok(trimmed.to_owned()),
        _ => Err(Error::schema(path, MESSAGE)),
    }
}

/// `installation.webhook_url` at `path`: a mapping keyed by the segments of [`WEBHOOK_ROLES`],
/// each an `http` or `https` URL whose host is not a loopback address, kept as given.
fn webhook_urls(value: &Value, path: &Path) -> Result<BTreeMap<AppRole, String>, Error> {
    let map = mapping(value, path)?;
    let mut urls = BTreeMap::new();
    for (key, url) in map {
        let Some((role, _)) = WEBHOOK_ROLES.iter().find(|(_, segment)| segment == key) else {
            let roles: Vec<&str> = WEBHOOK_ROLES.iter().map(|(_, segment)| *segment).collect();
            return Err(Error::schema(
                &path.key(key),
                format!("unknown key; the roles are {}", roles.join(", ")),
            ));
        };
        let url_path = path.key(key);
        let Some(text) = url.as_str().filter(|text| split_url(text).is_some()) else {
            return Err(Error::schema(
                &url_path,
                "must be an http or https URL with a host and no user info",
            ));
        };
        if is_loopback_host(origin_host(text)) {
            return Err(Error::schema(
                &url_path,
                format!(
                    "must not be a loopback address: GitHub cannot reach it; see {FORWARDING_INSTRUCTIONS}"
                ),
            ));
        }
        urls.insert(*role, text.to_owned());
    }
    Ok(urls)
}

/// `installation.config_repository` at `path`, `value` when given, against the repositories
/// `projects` serve, compared ignoring ASCII case.
fn config_repository(
    value: Option<&Value>,
    path: &Path,
    projects: &[ProjectRecord],
) -> Result<Option<String>, Error> {
    let mut served: Vec<&str> = Vec::new();
    for repository in projects
        .iter()
        .flat_map(|project| project.repositories())
        .map(|repository| repository.repository.as_str())
    {
        if !served
            .iter()
            .any(|seen| seen.eq_ignore_ascii_case(repository))
        {
            served.push(repository);
        }
    }
    match value {
        None | Some(Value::Null) => match served.as_slice() {
            [] => Ok(None),
            [only] => Ok(Some((*only).to_owned())),
            _ => Err(Error::schema(
                path,
                "is missing: the plane serves several repositories, so it must name the one whose owners administer the plane",
            )),
        },
        Some(value) => {
            let given = owner_and_name(value, path)?;
            if served.iter().any(|repo| repo.eq_ignore_ascii_case(&given)) {
                Ok(Some(given))
            } else {
                Err(Error::schema(path, "names no repository the plane serves"))
            }
        }
    }
}

/// Where a `providers` mapping is read.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ProvidersHome {
    /// `mintswarm.yaml`, which takes every kind.
    Plane,
    /// The installation document, which refuses `kind: proxy`: trusting a proxy address is the
    /// host's setting.
    Installation,
}

/// The `providers` mapping at `path`, keyed by provider id. A second proxy provider reading the
/// header another one reads is refused at its `header`.
fn providers(
    value: &Value,
    path: &Path,
    home: ProvidersHome,
) -> Result<BTreeMap<ProviderId, ProviderSettings>, Error> {
    let map = mapping(value, path)?;
    let mut providers = BTreeMap::new();
    let mut headers: Vec<String> = Vec::new();
    for (id, entry) in map {
        let entry_path = path.key(id);
        if id.is_empty() {
            return Err(Error::schema(
                &entry_path,
                "a provider id must not be empty",
            ));
        }
        if home == ProvidersHome::Installation
            && entry.get("kind").and_then(Value::as_str) == Some("proxy")
        {
            return Err(Error::schema(
                &entry_path.key("kind"),
                format!(
                    "a proxy provider is defined only in mintswarm.yaml, never in {INSTALLATION_FILE}: its trusted proxy addresses are the host's setting"
                ),
            ));
        }
        let provider = provider(entry, &entry_path)?;
        if let ProviderKind::Proxy(proxy) = &provider.kind {
            if headers.contains(&proxy.header) {
                return Err(Error::schema(
                    &entry_path.key("header"),
                    "another proxy provider reads this header, and each proxy provider's header is its own",
                ));
            }
            headers.push(proxy.header.clone());
        }
        providers.insert(ProviderId(id.clone()), provider);
    }
    Ok(providers)
}

/// One `providers` entry at `path`.
fn provider(value: &Value, path: &Path) -> Result<ProviderSettings, Error> {
    let map = mapping(value, path)?;
    let kind_path = path.key("kind");
    let kind = match map.get("kind") {
        Some(Value::String(kind))
            if ["github", "oidc", "token", "proxy"].contains(&kind.as_str()) =>
        {
            kind.as_str()
        }
        Some(_) => {
            return Err(Error::schema(
                &kind_path,
                "must be github, oidc, token or proxy",
            ));
        }
        None => return Err(Error::schema(&kind_path, "is missing")),
    };
    let kind = match kind {
        "github" => {
            only_keys(map, path, &["kind", "admission", "session_limits"])?;
            let admission_path = path.key("admission");
            let admission = map
                .get("admission")
                .ok_or_else(|| Error::schema(&admission_path, "is missing"))?;
            ProviderKind::GitHub(admission_rule(admission, &admission_path)?)
        }
        "oidc" => ProviderKind::Oidc(oidc(map, path)?),
        "proxy" => ProviderKind::Proxy(proxy(map, path)?),
        _ => {
            only_keys(map, path, &["kind", "session_limits"])?;
            ProviderKind::Token
        }
    };
    let session_limits = match map.get("session_limits") {
        None | Some(Value::Null) => SessionLimits::default(),
        Some(value) => session_limits(value, &path.key("session_limits"))?,
    };
    Ok(ProviderSettings {
        kind,
        session_limits,
    })
}

/// What the proxy `providers` entry `map` at `path` takes: `header`, a gRPC text metadata key
/// that is neither one the plane reads itself nor a forwarding header, and `trusted_proxies`, a
/// non-empty list of IP addresses or CIDR ranges.
fn proxy(map: &Map<String, Value>, path: &Path) -> Result<ProxySettings, Error> {
    only_keys(
        map,
        path,
        &["kind", "header", "trusted_proxies", "session_limits"],
    )?;
    let header_path = path.key("header");
    let header = match map.get("header") {
        None | Some(Value::Null) => return Err(Error::schema(&header_path, "is missing")),
        Some(Value::String(header)) => proxy_header(header, &header_path)?,
        Some(_) => return Err(Error::schema(&header_path, "must be a header name")),
    };
    let trusted_path = path.key("trusted_proxies");
    let items = match map.get("trusted_proxies") {
        None | Some(Value::Null) => &Vec::new(),
        Some(value) => sequence(value, &trusted_path)?,
    };
    if items.is_empty() {
        return Err(Error::schema(
            &trusted_path,
            "must list at least one trusted proxy address: a proxy provider trusts its header only from them",
        ));
    }
    let trusted_proxies = items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            item.as_str().and_then(TrustedProxy::parse).ok_or_else(|| {
                Error::schema(
                    &trusted_path.index(index),
                    "must be an IP address or a CIDR range, such as 172.30.87.2 or 10.0.0.0/8",
                )
            })
        })
        .collect::<Result<_, _>>()?;
    Ok(ProxySettings {
        header,
        trusted_proxies,
    })
}

/// A proxy provider's `header` at `path`, lowercased: a gRPC text metadata key (digits,
/// letters, `_`, `-` and `.`, not ending in `-bin`), not one of [`REFUSED_PROXY_HEADERS`] and
/// not starting with `grpc-` or [`PROXY_METADATA_PREFIX`].
fn proxy_header(text: &str, path: &Path) -> Result<String, Error> {
    let header = text.to_ascii_lowercase();
    let key = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.');
    if header.is_empty() || !header.bytes().all(key) {
        return Err(Error::schema(
            path,
            "must be a header name of digits, letters, '_', '-' and '.'",
        ));
    }
    if header.ends_with("-bin") {
        return Err(Error::schema(
            path,
            "must not end in -bin, which names binary gRPC metadata",
        ));
    }
    if REFUSED_PROXY_HEADERS.contains(&header.as_str())
        || header.starts_with("grpc-")
        || header.starts_with(PROXY_METADATA_PREFIX)
    {
        return Err(Error::schema(
            path,
            "must not be a header the plane reads itself, a forwarding header, or one starting with grpc- or x-mintswarm-proxy-",
        ));
    }
    Ok(header)
}

/// What the oidc `providers` entry `map` at `path` takes.
fn oidc(map: &Map<String, Value>, path: &Path) -> Result<OidcSettings, Error> {
    only_keys(
        map,
        path,
        &[
            "kind",
            "issuer",
            "client_id",
            "client_secret",
            "scopes",
            "admission",
            "session_limits",
        ],
    )?;
    let issuer_path = path.key("issuer");
    let issuer = match map.get("issuer") {
        None | Some(Value::Null) => return Err(Error::schema(&issuer_path, "is missing")),
        Some(value) => oidc_issuer(value, &issuer_path)?,
    };
    let client_id_path = path.key("client_id");
    let client_id = match map.get("client_id") {
        Some(Value::String(id)) if !id.is_empty() => id.clone(),
        None | Some(Value::Null) => return Err(Error::schema(&client_id_path, "is missing")),
        Some(_) => return Err(Error::schema(&client_id_path, "must be a non-empty string")),
    };
    let client_secret = match map.get("client_secret") {
        None | Some(Value::Null) => None,
        Some(Value::String(name)) if !name.is_empty() => Some(SecretRef(name.clone())),
        Some(_) => {
            return Err(Error::schema(
                &path.key("client_secret"),
                "must be a non-empty string",
            ));
        }
    };
    let scopes = match map.get("scopes") {
        None | Some(Value::Null) => Vec::new(),
        Some(value) => strings(value, &path.key("scopes"))?,
    };
    let admission_path = path.key("admission");
    let admission = match map.get("admission") {
        None | Some(Value::Null) => return Err(Error::schema(&admission_path, "is missing")),
        Some(value) => claim_rule(value, &admission_path)?,
    };
    Ok(OidcSettings {
        issuer,
        client_id,
        client_secret,
        scopes,
        admission,
    })
}

/// An oidc provider's `issuer` at `path`: an `https` URL, or `http` on a loopback host, with no
/// user info, query or fragment, kept as written.
fn oidc_issuer(value: &Value, path: &Path) -> Result<String, Error> {
    const MESSAGE: &str =
        "must be an https URL, or http on a loopback host, with no user info, query or fragment";
    let Some(text) = value.as_str() else {
        return Err(Error::schema(path, MESSAGE));
    };
    let Some((host, after)) = split_url(text) else {
        return Err(Error::schema(path, MESSAGE));
    };
    let secure = text.starts_with("https://") || is_loopback_host(host);
    if !secure || after.contains(['?', '#']) {
        return Err(Error::schema(path, MESSAGE));
    }
    Ok(text.to_owned())
}

/// An oidc provider's `admission` at `path`: a mapping with `claims`, a non-empty mapping of
/// claim names to non-empty lists of non-empty strings.
fn claim_rule(value: &Value, path: &Path) -> Result<ClaimRule, Error> {
    let map = mapping(value, path)?;
    only_keys(map, path, &["claims"])?;
    let claims_path = path.key("claims");
    let claims_map = match map.get("claims") {
        None | Some(Value::Null) => return Err(Error::schema(&claims_path, "is missing")),
        Some(value) => mapping(value, &claims_path)?,
    };
    if claims_map.is_empty() {
        return Err(Error::schema(
            &claims_path,
            "must name at least one claim and the values that admit",
        ));
    }
    let mut claims = BTreeMap::new();
    for (name, accepted) in claims_map {
        let name_path = claims_path.key(name);
        if name.is_empty() {
            return Err(Error::schema(&name_path, "a claim name must not be empty"));
        }
        claims.insert(name.clone(), strings(accepted, &name_path)?);
    }
    Ok(ClaimRule { claims })
}

/// A non-empty list of non-empty strings at `path`.
fn strings(value: &Value, path: &Path) -> Result<Vec<String>, Error> {
    let items = sequence(value, path)?;
    if items.is_empty() {
        return Err(Error::schema(path, "must not be empty"));
    }
    items
        .iter()
        .enumerate()
        .map(|(index, item)| match item {
            Value::String(text) if !text.is_empty() => Ok(text.clone()),
            _ => Err(Error::schema(
                &path.index(index),
                "must be a non-empty string",
            )),
        })
        .collect()
}

/// A github provider's `admission` at `path`.
fn admission_rule(value: &Value, path: &Path) -> Result<GitHubAdmission, Error> {
    let map = mapping(value, path)?;
    only_keys(map, path, &["organisations", "logins", "role"])?;
    if map.is_empty() {
        return Err(Error::schema(
            path,
            "must give at least one of organisations, logins and role",
        ));
    }
    let names = |key: &str| -> Result<Vec<String>, Error> {
        let Some(value) = map.get(key) else {
            return Ok(Vec::new());
        };
        let list_path = path.key(key);
        let items = sequence(value, &list_path)?;
        if items.is_empty() {
            return Err(Error::schema(&list_path, "must not be empty"));
        }
        items
            .iter()
            .enumerate()
            .map(|(index, item)| match item {
                Value::String(name) if !name.is_empty() => Ok(name.clone()),
                _ => Err(Error::schema(
                    &list_path.index(index),
                    "must be a non-empty string",
                )),
            })
            .collect()
    };
    let role = match map.get("role") {
        None => None,
        Some(value) => Some(admission_role(value, &path.key("role"))?),
    };
    Ok(GitHubAdmission {
        organisations: names("organisations")?,
        logins: names("logins")?,
        role,
    })
}

/// `admission.role` at `path`: write or higher.
fn admission_role(value: &Value, path: &Path) -> Result<RepoRole, Error> {
    const ROLES: [(&str, RepoRole); 3] = [
        ("write", RepoRole::Write),
        ("maintain", RepoRole::Maintain),
        ("admin", RepoRole::Admin),
    ];
    value
        .as_str()
        .and_then(|name| ROLES.iter().find(|(known, _)| *known == name))
        .map(|(_, role)| *role)
        .ok_or_else(|| {
            Error::schema(
                path,
                "must be write or higher: write, maintain or admin, since a lower role admits people who cannot push",
            )
        })
}

/// `session_limits` at `path`: `idle` and `absolute`, each whole positive seconds, the default
/// for each one absent.
fn session_limits(value: &Value, path: &Path) -> Result<SessionLimits, Error> {
    let map = mapping(value, path)?;
    only_keys(map, path, &["idle", "absolute"])?;
    let mut limits = SessionLimits::default();
    let seconds = |key: &str| -> Result<Option<Duration>, Error> {
        map.get(key)
            .map(|value| whole_seconds(value, &path.key(key)))
            .transpose()
    };
    if let Some(idle) = seconds("idle")? {
        limits.idle = idle;
    }
    if let Some(absolute) = seconds("absolute")? {
        limits.absolute = absolute;
    }
    Ok(limits)
}

/// The `bootstrap_operators` sequence at `path`.
fn bootstrap_operators(value: &Value, path: &Path) -> Result<Vec<BootstrapOperator>, Error> {
    sequence(value, path)?
        .iter()
        .enumerate()
        .map(|(index, item)| {
            item.as_str().and_then(bootstrap_operator).ok_or_else(|| {
                Error::schema(
                    &path.index(index),
                    "must be github:<user id>, token:<name> or oidc:<issuer>#<subject>",
                )
            })
        })
        .collect()
}

/// One bootstrap operator entry, or `None` when it has none of the three forms.
fn bootstrap_operator(text: &str) -> Option<BootstrapOperator> {
    if let Some(id) = text.strip_prefix("github:") {
        if id.is_empty() || !id.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        let id: i64 = id.parse().ok().filter(|&id| id > 0)?;
        return Some(BootstrapOperator::GitHub(GitHubUserId(id)));
    }
    if let Some(name) = text.strip_prefix("token:") {
        return (!name.is_empty()).then(|| BootstrapOperator::Token(name.to_owned()));
    }
    let rest = text.strip_prefix("oidc:")?;
    let (issuer, subject) = rest.split_once('#')?;
    if subject.is_empty() || split_url(issuer).is_none() {
        return None;
    }
    Some(BootstrapOperator::Oidc {
        issuer: issuer.to_owned(),
        subject: subject.to_owned(),
    })
}

/// `url` split after its authority, when it is an `http` or `https` URL with a host, no user
/// info, no whitespace and a numeric port if any: the host, unbracketed, and what follows the
/// authority.
fn split_url(url: &str) -> Option<(&str, &str)> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    if url.contains(char::is_whitespace) {
        return None;
    }
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, after) = rest.split_at(end);
    if authority.contains('@') {
        return None;
    }
    let (host, port) = match authority.strip_prefix('[') {
        Some(bracketed) => bracketed.split_once(']')?,
        None => authority.split_at(authority.find(':').unwrap_or(authority.len())),
    };
    if host.is_empty() {
        return None;
    }
    if !port.is_empty() {
        port.strip_prefix(':')?.parse::<u16>().ok()?;
    }
    Some((host, after))
}

/// The host of `url`, empty when it has none.
fn origin_host(url: &str) -> &str {
    split_url(url).map_or("", |(host, _)| host)
}

/// Whether `host` names a loopback address: `localhost` or a name under it, `127.0.0.0/8` or
/// `::1`.
fn is_loopback_host(host: &str) -> bool {
    let lower = host.to_ascii_lowercase();
    lower == "localhost"
        || lower.ends_with(".localhost")
        || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

#[cfg(test)]
mod tests {
    use super::{is_loopback_host, split_url, webhook_path};
    use mintswarm_domain::project::AppRole;

    #[test]
    fn urls_split_after_the_authority() {
        assert_eq!(split_url("https://x.test"), Some(("x.test", "")));
        assert_eq!(split_url("http://[::1]:80/p"), Some(("::1", "/p")));
        assert_eq!(split_url("https://x.test:8443?q"), Some(("x.test", "?q")));
        assert_eq!(split_url("https://u@x.test"), None);
        assert_eq!(split_url("https://x.test:port"), None);
        assert_eq!(split_url("ftp://x.test"), None);
        assert_eq!(split_url("https://"), None);
    }

    #[test]
    fn loopback_hosts_are_localhost_127_and_the_v6_loopback() {
        for host in [
            "localhost",
            "LocalHost",
            "app.localhost",
            "127.0.0.2",
            "::1",
        ] {
            assert!(is_loopback_host(host), "{host}");
        }
        for host in ["smee.io", "192.0.2.1", "::2", "localhost.example"] {
            assert!(!is_loopback_host(host), "{host}");
        }
    }

    #[test]
    fn each_role_has_its_own_receiver_path() {
        assert_eq!(webhook_path(AppRole::Bee), "/github/webhook/bee");
        assert_eq!(webhook_path(AppRole::Keeper), "/github/webhook/keeper");
        assert_eq!(webhook_path(AppRole::SignIn), "/github/webhook/envoy");
    }
}
