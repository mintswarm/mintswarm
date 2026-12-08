//! The fake's credentials: App JWTs checked against the registered keys, the installation and
//! user tokens it hands out, and the checks a REST call and a git request pass before they are
//! served.

use std::collections::BTreeMap;

use axum::http::{HeaderMap, StatusCode, header};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use jsonwebtoken::{Algorithm, DecodingKey, Validation};
use serde::Deserialize;

use super::{Refused, Shared, State, now, refuse};

/// How long an installation token lives.
const TOKEN_LIFETIME_SECS: u64 = 3600;

/// An installation token the fake minted.
#[derive(Clone, Debug)]
pub(super) struct InstallationGrant {
    /// The repository it is for, `owner/repo`.
    pub(super) repository: String,
    /// What it grants, each permission by name with its level.
    pub(super) permissions: BTreeMap<String, String>,
    /// The Unix time it expires at.
    pub(super) expires_at: u64,
}

/// The claims the fake reads from an App JWT.
#[derive(Deserialize)]
struct Claims {
    iss: String,
}

/// The rank of a permission level: `read` below `write` below `admin`; `None` for any other
/// word.
pub(super) fn rank(level: &str) -> Option<u8> {
    match level {
        "read" => Some(1),
        "write" => Some(2),
        "admin" => Some(3),
        _ => None,
    }
}

/// The token in an `Authorization: Bearer` (or GitHub's older `token`) header.
pub(super) fn bearer(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    (scheme.eq_ignore_ascii_case("bearer") || scheme.eq_ignore_ascii_case("token"))
        .then(|| token.trim())
        .filter(|token| !token.is_empty())
}

/// The index of the registered App whose key signed the JWT in `headers`: the App is chosen by
/// the JWT's unverified `iss`, its App id or its client id, and only that App's key then verifies
/// the RS256 signature and the expiry. Anything else is 401.
pub(super) fn app_from_jwt(shared: &Shared, headers: &HeaderMap) -> Result<usize, Refused> {
    let unauthorised = || {
        Box::new(refuse(
            StatusCode::UNAUTHORIZED,
            "A JSON web token could not be decoded",
        ))
    };
    let jwt = bearer(headers).ok_or_else(unauthorised)?;
    let mut unverified = Validation::new(Algorithm::RS256);
    unverified.insecure_disable_signature_validation();
    unverified.validate_exp = false;
    unverified.required_spec_claims.clear();
    let claims = jsonwebtoken::decode::<Claims>(jwt, &DecodingKey::from_secret(&[]), &unverified)
        .map_err(|_| unauthorised())?
        .claims;
    let (index, key) = shared
        .apps
        .iter()
        .enumerate()
        .find(|(_, (app, _))| app.app_id.to_string() == claims.iss || app.client_id == claims.iss)
        .and_then(|(index, (_, key))| key.as_ref().map(|key| (index, key)))
        .ok_or_else(unauthorised)?;
    let mut verified = Validation::new(Algorithm::RS256);
    verified.required_spec_claims = ["exp".to_owned(), "iss".to_owned()].into();
    jsonwebtoken::decode::<Claims>(jwt, key, &verified).map_err(|_| unauthorised())?;
    Ok(index)
}

/// Mints an installation token for the fake's repository with `permissions`, recording it.
pub(super) fn mint(
    state: &mut State,
    repository: String,
    permissions: BTreeMap<String, String>,
) -> (String, u64) {
    let token = format!("ghs_{}", state.fresh_hex());
    let expires_at = now() + TOKEN_LIFETIME_SECS;
    state.tokens.insert(
        token.clone(),
        InstallationGrant {
            repository,
            permissions,
            expires_at,
        },
    );
    state.minted += 1;
    (token, expires_at)
}

/// Grants a user token to the App at `app`, recording it.
pub(super) fn grant_user(state: &mut State, app: usize) -> String {
    let token = format!("ghu_{}", state.fresh_hex());
    state.user_tokens.insert(token.clone(), app);
    token
}

/// What a REST call needs of its token.
#[derive(Clone, Copy, Debug)]
pub(super) enum Need {
    /// Any grant on the repository.
    Read,
    /// `name` at `write` or above.
    Write(&'static str),
}

/// What the token in `headers` grants on the fake's repository: a minted, unexpired
/// installation token for it, or a user token whose App's installation covers it. An unknown or
/// expired token is 401, and one without `need` is 403.
pub(super) fn rest_grant(
    shared: &Shared,
    headers: &HeaderMap,
    need: Need,
) -> Result<BTreeMap<String, String>, Refused> {
    let unauthorised = || Box::new(refuse(StatusCode::UNAUTHORIZED, "Bad credentials"));
    let token = bearer(headers).ok_or_else(unauthorised)?;
    let permissions = {
        let state = shared.state();
        if let Some(grant) = state.tokens.get(token) {
            if grant.expires_at <= now() {
                return Err(unauthorised());
            }
            if !grant.repository.eq_ignore_ascii_case(&shared.full_name()) {
                return Err(forbidden());
            }
            grant.permissions.clone()
        } else if let Some(&app) = state.user_tokens.get(token) {
            match shared
                .apps
                .get(app)
                .and_then(|(app, _)| app.installation.as_ref())
            {
                Some(installation) => installation.permissions.clone(),
                None => {
                    return Err(forbidden());
                }
            }
        } else {
            return Err(unauthorised());
        }
    };
    let allowed = match need {
        Need::Read => !permissions.is_empty(),
        Need::Write(name) => permissions
            .get(name)
            .and_then(|level| rank(level))
            .is_some_and(|rank| rank >= 2),
    };
    if allowed {
        Ok(permissions)
    } else {
        Err(forbidden())
    }
}

/// GitHub's refusal of a token without the grant a call needs.
fn forbidden() -> Refused {
    Box::new(refuse(
        StatusCode::FORBIDDEN,
        "Resource not accessible by integration",
    ))
}

/// The App index behind the user token in `headers`; 401 for any other token.
pub(super) fn user_app(shared: &Shared, headers: &HeaderMap) -> Result<usize, Refused> {
    let token = bearer(headers)
        .ok_or_else(|| Box::new(refuse(StatusCode::UNAUTHORIZED, "Requires authentication")))?;
    let state = shared.state();
    if let Some(&app) = state.user_tokens.get(token) {
        return Ok(app);
    }
    if state.tokens.contains_key(token) {
        return Err(Box::new(refuse(
            StatusCode::FORBIDDEN,
            "You must authenticate with an access token authorised to a GitHub App",
        )));
    }
    Err(Box::new(refuse(
        StatusCode::UNAUTHORIZED,
        "Bad credentials",
    )))
}

/// Whether a git request's `Authorization: Basic` header carries, as its password, a minted,
/// unexpired installation token for the fake's repository, with `contents: write` when `push`
/// is set. It answers the Basic username, for `REMOTE_USER`.
pub(super) fn git_user(shared: &Shared, headers: &HeaderMap, push: bool) -> Option<String> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, encoded) = value.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("basic") {
        return None;
    }
    let decoded = String::from_utf8(STANDARD.decode(encoded.trim()).ok()?).ok()?;
    let (user, password) = decoded.split_once(':')?;
    let state = shared.state();
    let grant = state.tokens.get(password)?;
    let writes = grant
        .permissions
        .get("contents")
        .and_then(|level| rank(level))
        .is_some_and(|rank| rank >= 2);
    (grant.expires_at > now()
        && grant.repository.eq_ignore_ascii_case(&shared.full_name())
        && (!push || writes))
        .then(|| user.to_owned())
}
