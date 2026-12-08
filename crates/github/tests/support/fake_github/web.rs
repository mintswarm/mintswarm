//! The fake's web base: the device flow, which approves on its own. A flow's first poll is
//! pending and its next is granted, and every reply names a zero interval, so a client polls at
//! once.

use std::sync::Arc;

use axum::body::to_bytes;
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode};
use axum::response::Response;
use serde_json::json;

use super::{BODY_LIMIT, Shared, auth, json, pairs, refuse};

/// The `grant_type` of a device-flow poll.
const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";
/// How long a device code lives, in seconds.
const DEVICE_LIFETIME_SECS: u64 = 900;

/// A device flow started and not yet granted.
#[derive(Debug)]
pub(super) struct Device {
    /// The index of the App whose client id started it.
    app: usize,
    /// How many times it was polled.
    polls: u32,
}

/// Serves one web request: only the device flow's two form posts.
pub(super) async fn handle(State(shared): State<Arc<Shared>>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    if parts.method != Method::POST {
        return refuse(StatusCode::NOT_FOUND, "Not Found");
    }
    let Ok(body) = to_bytes(body, BODY_LIMIT).await else {
        return refuse(StatusCode::BAD_REQUEST, "Problems reading the body");
    };
    let Some(fields) = std::str::from_utf8(&body).ok().and_then(pairs) else {
        return oauth_error("invalid_request");
    };
    let field = |key: &str| {
        fields
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    };
    let only = |keys: &[&str]| fields.iter().all(|(name, _)| keys.contains(&name.as_str()));
    match parts.uri.path() {
        "/login/device/code" => {
            if !only(&["client_id", "scope"]) {
                return refuse(StatusCode::UNPROCESSABLE_ENTITY, "Invalid request");
            }
            let Some(app) = field("client_id").and_then(|client_id| {
                shared
                    .apps
                    .iter()
                    .position(|(app, _)| app.client_id == client_id)
            }) else {
                return refuse(StatusCode::NOT_FOUND, "Not Found");
            };
            let (device_code, user_code) = {
                let mut state = shared.state();
                let device_code = state.fresh_hex();
                let user = state.fresh_hex().to_ascii_uppercase();
                state
                    .devices
                    .insert(device_code.clone(), Device { app, polls: 0 });
                (device_code, format!("{}-{}", &user[..4], &user[4..8]))
            };
            json(
                StatusCode::OK,
                &json!({
                    "device_code": device_code,
                    "user_code": user_code,
                    "verification_uri": format!("{}/login/device", shared.web_base),
                    "expires_in": DEVICE_LIFETIME_SECS,
                    "interval": 0,
                }),
            )
        }
        "/login/oauth/access_token" => {
            if !only(&["client_id", "device_code", "grant_type"]) {
                return refuse(StatusCode::UNPROCESSABLE_ENTITY, "Invalid request");
            }
            if field("grant_type") != Some(DEVICE_GRANT) {
                return oauth_error("unsupported_grant_type");
            }
            let mut state = shared.state();
            let Some(device) = field("device_code").and_then(|code| state.devices.get_mut(code))
            else {
                return oauth_error("incorrect_device_code");
            };
            let app = device.app;
            let client_id = shared.apps.get(app).map(|(app, _)| app.client_id.as_str());
            if field("client_id") != client_id {
                return oauth_error("incorrect_client_credentials");
            }
            device.polls += 1;
            if device.polls == 1 {
                return oauth_error("authorization_pending");
            }
            if let Some(code) = field("device_code") {
                state.devices.remove(code);
            }
            let token = auth::grant_user(&mut state, app);
            json(
                StatusCode::OK,
                &json!({ "access_token": token, "token_type": "bearer", "scope": "" }),
            )
        }
        _ => refuse(StatusCode::NOT_FOUND, "Not Found"),
    }
}

/// An OAuth error reply, which GitHub sends with 200.
fn oauth_error(error: &str) -> Response {
    json(StatusCode::OK, &json!({ "error": error }))
}
