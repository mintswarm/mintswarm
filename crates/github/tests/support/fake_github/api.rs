//! The fake's REST API: the installation lookup and access tokens, the git data calls (reading a
//! ref, a commit and a tree, and creating a commit and a ref), rulesets and the rules for a
//! branch, pulls, the user's installations and their repositories, and each App's own hook
//! configuration. Each accepts only the form GitHub documents and answers 422 to any other. Every
//! request's method and path is recorded before it is served.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::body::to_bytes;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::Response;
use serde_json::{Map, Value, json};

use super::auth::{self, Need};
use super::git;
use super::{
    BODY_LIMIT, FakeHook, FakePull, Refused, Shared, StoredRuleset, is_sha, json, pairs,
    percent_decode, refuse,
};
use crate::rulesets::{ActorType, BypassMode, Enforcement, Rule, Ruleset, RulesetTarget};

/// The fake repository's numeric id.
const REPO_ID: u64 = 1;
/// The source type of a ruleset the repository holds.
const REPOSITORY_SOURCE: &str = "Repository";
/// The largest page GitHub serves.
const MAX_PER_PAGE: u64 = 100;

/// A request's parts the endpoints read.
struct Call<'a> {
    headers: &'a HeaderMap,
    query: Vec<(String, String)>,
    body: &'a [u8],
}

/// Serves one REST request.
pub(super) async fn handle(State(shared): State<Arc<Shared>>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    shared
        .state()
        .api_requests
        .push((parts.method.to_string(), parts.uri.path().to_owned()));
    let Ok(body) = to_bytes(body, BODY_LIMIT).await else {
        return refuse(StatusCode::BAD_REQUEST, "Problems reading the body");
    };
    let Some(query) = pairs(parts.uri.query().unwrap_or_default()) else {
        return *unprocessable("The query does not decode");
    };
    let Some(segments) = parts
        .uri
        .path()
        .split('/')
        .skip(1)
        .map(|segment| percent_decode(segment, false))
        .collect::<Option<Vec<String>>>()
    else {
        return *not_found();
    };
    let segments: Vec<&str> = segments.iter().map(String::as_str).collect();
    let call = Call {
        headers: &parts.headers,
        query,
        body: &body,
    };
    let result = match (&parts.method, segments.as_slice()) {
        (&Method::GET, ["repos", owner, repo, "installation"]) if shared.is_repo(owner, repo) => {
            repo_installation(&shared, &call)
        }
        (&Method::POST, ["app", "installations", id, "access_tokens"]) => {
            access_token(&shared, &call, id)
        }
        (&Method::GET, ["app", "hook", "config"]) => read_hook(&shared, &call),
        (&Method::PATCH, ["app", "hook", "config"]) => update_hook(&shared, &call),
        (&Method::GET, ["user", "installations"]) => user_installations(&shared, &call),
        (&Method::GET, ["user", "installations", id, "repositories"]) => {
            user_repositories(&shared, &call, id)
        }
        (method, ["repos", owner, repo, rest @ ..]) if shared.is_repo(owner, repo) => {
            repository(&shared, &call, method, rest).await
        }
        _ => Err(not_found()),
    };
    result.unwrap_or_else(|refused| *refused)
}

/// Serves a call under `/repos/{owner}/{repo}/`, `rest` being the segments after it.
async fn repository(
    shared: &Shared,
    call: &Call<'_>,
    method: &Method,
    rest: &[&str],
) -> Result<Response, Refused> {
    match (method, rest) {
        (&Method::GET, ["git", "ref", "heads", branch @ ..]) if !branch.is_empty() => {
            read_ref(shared, call, &branch.join("/")).await
        }
        (&Method::GET, ["git", "commits", sha]) => read_commit(shared, call, sha).await,
        (&Method::GET, ["git", "trees", sha]) => read_tree(shared, call, sha).await,
        (&Method::POST, ["git", "commits"]) => create_commit(shared, call).await,
        (&Method::POST, ["git", "refs"]) => create_ref(shared, call).await,
        (&Method::GET, ["rulesets"]) => list_rulesets(shared, call),
        (&Method::GET, ["rulesets", id]) => read_ruleset(shared, call, id),
        (&Method::POST, ["rulesets"]) => create_ruleset(shared, call),
        (&Method::GET, ["rules", "branches", branch @ ..]) if !branch.is_empty() => {
            branch_rules(shared, call, &branch.join("/")).await
        }
        (&Method::POST, ["pulls"]) => open_pull(shared, call).await,
        (&Method::GET, ["pulls"]) => list_pulls(shared, call),
        _ => Err(not_found()),
    }
}

/// `GET /repos/{owner}/{repo}/installation`: the installation of the JWT's App.
fn repo_installation(shared: &Shared, call: &Call<'_>) -> Result<Response, Refused> {
    no_query(call)?;
    let app = auth::app_from_jwt(shared, call.headers)?;
    let (app, _) = &shared.apps[app];
    let installation = app.installation.as_ref().ok_or_else(not_found)?;
    Ok(json(
        StatusCode::OK,
        &json!({
            "id": installation.id,
            "app_id": app.app_id,
            "app_slug": app.slug,
            "target_type": "User",
            "account": { "login": shared.owner },
            "repository_selection": "selected",
            "permissions": installation.permissions,
        }),
    ))
}

/// `GET /app/hook/config`: the JWT's App's hook configuration, its secret masked.
fn read_hook(shared: &Shared, call: &Call<'_>) -> Result<Response, Refused> {
    no_query(call)?;
    let app = auth::app_from_jwt(shared, call.headers)?;
    let app_id = shared.apps[app].0.app_id;
    let hook = shared
        .state()
        .hooks
        .get(&app_id)
        .cloned()
        .unwrap_or_default();
    Ok(json(StatusCode::OK, &hook_json(&hook)))
}

/// `PATCH /app/hook/config`: changes the JWT's App's hook configuration with the documented keys
/// `url`, `content_type` (`json` or `form`), `secret` and `insecure_ssl` (`"0"` or `"1"`), and
/// answers it with its secret masked. Any other key, `active` among them, is 422.
fn update_hook(shared: &Shared, call: &Call<'_>) -> Result<Response, Refused> {
    no_query(call)?;
    let app = auth::app_from_jwt(shared, call.headers)?;
    let app_id = shared.apps[app].0.app_id;
    let body = object(call.body)?;
    only_keys(&body, &["url", "content_type", "secret", "insecure_ssl"])?;
    let text = |key: &str| match body.get(key) {
        None => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(unprocessable("Invalid request")),
    };
    let url = text("url")?;
    let content_type = text("content_type")?;
    if content_type
        .as_deref()
        .is_some_and(|kind| !matches!(kind, "json" | "form"))
    {
        return Err(unprocessable("content_type"));
    }
    let insecure_ssl = text("insecure_ssl")?;
    if insecure_ssl
        .as_deref()
        .is_some_and(|value| !matches!(value, "0" | "1"))
    {
        return Err(unprocessable("insecure_ssl"));
    }
    let secret = text("secret")?;
    let mut state = shared.state();
    let hook = state.hooks.entry(app_id).or_default();
    if let Some(url) = url {
        hook.url = url;
    }
    if let Some(content_type) = content_type {
        hook.content_type = content_type;
    }
    if let Some(insecure_ssl) = insecure_ssl {
        hook.insecure_ssl = insecure_ssl;
    }
    if let Some(secret) = secret {
        hook.secret = Some(secret).filter(|secret| !secret.is_empty());
    }
    let reply = hook_json(hook);
    drop(state);
    Ok(json(StatusCode::OK, &reply))
}

/// A hook configuration as GitHub answers it, its secret masked when one is set.
fn hook_json(hook: &FakeHook) -> Value {
    let mut reply = json!({
        "url": hook.url,
        "content_type": hook.content_type,
        "insecure_ssl": hook.insecure_ssl,
    });
    if hook.secret.is_some() {
        reply["secret"] = json!("********");
    }
    reply
}

/// `POST /app/installations/{id}/access_tokens`: a token for the fake's repository, at most the
/// installation's permissions, for a JWT of the installation's own App.
fn access_token(shared: &Shared, call: &Call<'_>, id: &str) -> Result<Response, Refused> {
    no_query(call)?;
    let app = auth::app_from_jwt(shared, call.headers)?;
    let installation = id
        .parse::<u64>()
        .ok()
        .and_then(|id| shared.installation(id))
        .filter(|(owner, _)| *owner == app)
        .map(|(_, installation)| installation)
        .ok_or_else(not_found)?;
    let body = if call.body.is_empty() {
        Map::new()
    } else {
        object(call.body)?
    };
    only_keys(&body, &["repositories", "repository_ids", "permissions"])?;
    let mut named = false;
    if let Some(names) = body.get("repositories") {
        for name in array(names)? {
            let name = name.as_str().ok_or_else(|| unprocessable("repositories"))?;
            if !name.eq_ignore_ascii_case(&shared.repo) {
                return Err(unprocessable(
                    "There is at least one repository that does not exist or is not accessible to the parent installation.",
                ));
            }
            named = true;
        }
    }
    if let Some(ids) = body.get("repository_ids") {
        for id in array(ids)? {
            if id.as_u64() != Some(REPO_ID) {
                return Err(unprocessable(
                    "There is at least one repository that does not exist or is not accessible to the parent installation.",
                ));
            }
            named = true;
        }
    }
    let permissions = match body.get("permissions") {
        None => installation.permissions.clone(),
        Some(Value::Object(asked)) => {
            let mut permissions = BTreeMap::new();
            for (name, level) in asked {
                let level = level.as_str().ok_or_else(|| unprocessable("permissions"))?;
                let asked_rank = auth::rank(level).ok_or_else(|| unprocessable("permissions"))?;
                let granted = installation
                    .permissions
                    .get(name)
                    .and_then(|granted| auth::rank(granted));
                if granted.is_none_or(|granted| granted < asked_rank) {
                    return Err(unprocessable(
                        "The permissions requested are not granted to this installation.",
                    ));
                }
                permissions.insert(name.clone(), level.to_owned());
            }
            permissions
        }
        Some(_) => return Err(unprocessable("permissions")),
    };
    let (token, expires_at) = {
        let mut state = shared.state();
        auth::mint(&mut state, shared.full_name(), permissions.clone())
    };
    let mut reply = json!({
        "token": token,
        "expires_at": mintswarm_domain::time::format_utc_seconds(expires_at),
        "permissions": permissions,
        "repository_selection": "selected",
    });
    if named {
        reply["repositories"] = json!([repository_json(shared)]);
    }
    Ok(json(StatusCode::CREATED, &reply))
}

/// `GET /user/installations`: the installation of the user token's App, if it has one.
fn user_installations(shared: &Shared, call: &Call<'_>) -> Result<Response, Refused> {
    let page = page(call, &[])?;
    let app = auth::user_app(shared, call.headers)?;
    let (app, _) = &shared.apps[app];
    let installations: Vec<Value> = app
        .installation
        .iter()
        .map(|installation| {
            json!({
                "id": installation.id,
                "app_id": app.app_id,
                "app_slug": app.slug,
                "target_type": "User",
                "account": { "login": shared.owner },
                "repository_selection": "selected",
                "permissions": installation.permissions,
            })
        })
        .collect();
    let total = installations.len();
    let installations = if page == 1 { installations } else { Vec::new() };
    Ok(json(
        StatusCode::OK,
        &json!({ "total_count": total, "installations": installations }),
    ))
}

/// `GET /user/installations/{id}/repositories`: the fake's repository, when `id` is the user
/// token's App's installation.
fn user_repositories(shared: &Shared, call: &Call<'_>, id: &str) -> Result<Response, Refused> {
    let page = page(call, &[])?;
    let app = auth::user_app(shared, call.headers)?;
    let (app, _) = &shared.apps[app];
    let covered = app
        .installation
        .as_ref()
        .is_some_and(|installation| id.parse::<u64>().ok() == Some(installation.id));
    if !covered {
        return Err(not_found());
    }
    let repositories = if page == 1 {
        vec![repository_json(shared)]
    } else {
        Vec::new()
    };
    Ok(json(
        StatusCode::OK,
        &json!({ "total_count": 1, "repositories": repositories }),
    ))
}

/// `GET /repos/{owner}/{repo}/git/ref/heads/{branch}`: the branch's commit, or 404 when the
/// branch is absent, an empty repository included.
async fn read_ref(shared: &Shared, call: &Call<'_>, branch: &str) -> Result<Response, Refused> {
    no_query(call)?;
    auth::rest_grant(shared, call.headers, Need::Read)?;
    let name = format!("refs/heads/{branch}");
    let sha = git::rev_parse(shared, &format!("{name}^{{commit}}"))
        .await
        .ok_or_else(not_found)?;
    Ok(json(StatusCode::OK, &ref_json(&name, &sha)))
}

/// `GET /repos/{owner}/{repo}/git/commits/{sha}`: the commit's id and its tree's, or 404 when
/// the repository holds no commit with that id.
async fn read_commit(shared: &Shared, call: &Call<'_>, sha: &str) -> Result<Response, Refused> {
    no_query(call)?;
    auth::rest_grant(shared, call.headers, Need::Read)?;
    if !is_sha(sha) {
        return Err(not_found());
    }
    let tree = git::commit_tree_id(shared, sha)
        .await
        .ok_or_else(not_found)?;
    Ok(json(
        StatusCode::OK,
        &json!({ "sha": sha, "tree": { "sha": tree } }),
    ))
}

/// `GET /repos/{owner}/{repo}/git/trees/{sha}`, without recursion: the tree's entries, or 404
/// when the repository holds no object with that id and 422 when the object is not a tree.
async fn read_tree(shared: &Shared, call: &Call<'_>, sha: &str) -> Result<Response, Refused> {
    no_query(call)?;
    auth::rest_grant(shared, call.headers, Need::Read)?;
    if !is_sha(sha) || git::object_type(shared, sha).await.is_none() {
        return Err(not_found());
    }
    let entries = git::tree_entries(shared, sha)
        .await
        .ok_or_else(|| unprocessable("Invalid tree info"))?;
    let tree: Vec<Value> = entries
        .iter()
        .map(|entry| {
            json!({
                "path": entry.name,
                "mode": entry.mode,
                "type": entry.kind,
                "sha": entry.sha,
            })
        })
        .collect();
    Ok(json(
        StatusCode::OK,
        &json!({ "sha": sha, "tree": tree, "truncated": false }),
    ))
}

/// `POST /repos/{owner}/{repo}/git/commits`: a commit of a tree the repository holds, given by
/// its SHA, with parents the repository holds.
async fn create_commit(shared: &Shared, call: &Call<'_>) -> Result<Response, Refused> {
    no_query(call)?;
    auth::rest_grant(shared, call.headers, Need::Write("contents"))?;
    let body = object(call.body)?;
    only_keys(
        &body,
        &[
            "message",
            "tree",
            "parents",
            "author",
            "committer",
            "signature",
        ],
    )?;
    let message = body
        .get("message")
        .and_then(Value::as_str)
        .ok_or_else(|| unprocessable("message is required"))?;
    let tree = body
        .get("tree")
        .and_then(Value::as_str)
        .filter(|tree| is_sha(tree))
        .ok_or_else(|| unprocessable("tree is not a SHA"))?;
    if git::object_type(shared, tree).await.as_deref() != Some("tree") {
        return Err(unprocessable("Tree SHA does not exist"));
    }
    let mut parents = Vec::new();
    if let Some(listed) = body.get("parents") {
        for parent in array(listed)? {
            let parent = parent
                .as_str()
                .filter(|parent| is_sha(parent))
                .ok_or_else(|| unprocessable("parents"))?;
            if git::object_type(shared, parent).await.as_deref() != Some("commit") {
                return Err(unprocessable(
                    "Parent SHA does not exist or is not a commit object",
                ));
            }
            parents.push(parent.to_owned());
        }
    }
    for person in ["author", "committer"] {
        if let Some(value) = body.get(person) {
            let fields = value.as_object().ok_or_else(|| unprocessable(person))?;
            let named = ["name", "email"]
                .iter()
                .all(|field| fields.get(*field).is_some_and(Value::is_string));
            if !named || fields.get("date").is_some_and(|date| !date.is_string()) {
                return Err(unprocessable(person));
            }
        }
    }
    if body
        .get("signature")
        .is_some_and(|signature| !signature.is_string())
    {
        return Err(unprocessable("signature"));
    }
    let sha = git::commit_tree(shared, tree, &parents, message)
        .await
        .ok_or_else(|| {
            Box::new(refuse(
                StatusCode::INTERNAL_SERVER_ERROR,
                "git commit-tree failed",
            ))
        })?;
    shared.state().writes += 1;
    let parents: Vec<Value> = parents.iter().map(|sha| json!({ "sha": sha })).collect();
    Ok(json(
        StatusCode::CREATED,
        &json!({
            "sha": sha,
            "message": message,
            "tree": { "sha": tree },
            "parents": parents,
        }),
    ))
}

/// `POST /repos/{owner}/{repo}/git/refs`: a new ref at a commit; an existing ref is 422.
async fn create_ref(shared: &Shared, call: &Call<'_>) -> Result<Response, Refused> {
    no_query(call)?;
    auth::rest_grant(shared, call.headers, Need::Write("contents"))?;
    let body = object(call.body)?;
    only_keys(&body, &["ref", "sha"])?;
    let name = body
        .get("ref")
        .and_then(Value::as_str)
        .filter(|name| name.starts_with("refs/") && name.matches('/').count() >= 2)
        .ok_or_else(|| unprocessable("Reference name is not valid"))?;
    let sha = body
        .get("sha")
        .and_then(Value::as_str)
        .filter(|sha| is_sha(sha))
        .ok_or_else(|| unprocessable("sha is not a SHA"))?;
    if !git::is_ref_name(shared, name).await {
        return Err(unprocessable("Reference name is not valid"));
    }
    if git::object_type(shared, sha).await.as_deref() != Some("commit") {
        return Err(unprocessable("Object does not exist"));
    }
    if !git::create_ref(shared, name, sha).await {
        return Err(unprocessable("Reference already exists"));
    }
    shared.state().writes += 1;
    Ok(json(StatusCode::CREATED, &ref_json(name, sha)))
}

/// `GET /repos/{owner}/{repo}/rulesets`: a summary of each ruleset.
fn list_rulesets(shared: &Shared, call: &Call<'_>) -> Result<Response, Refused> {
    let page = page(call, &[])?;
    auth::rest_grant(shared, call.headers, Need::Read)?;
    let summaries: Vec<Value> = if page == 1 {
        shared
            .state()
            .rulesets
            .iter()
            .map(|stored| {
                json!({
                    "id": stored.id,
                    "name": stored.ruleset.name,
                    "target": stored.ruleset.target,
                    "enforcement": stored.ruleset.enforcement,
                    "source_type": REPOSITORY_SOURCE,
                    "source": shared.full_name(),
                })
            })
            .collect()
    } else {
        Vec::new()
    };
    Ok(json(StatusCode::OK, &Value::Array(summaries)))
}

/// `GET /repos/{owner}/{repo}/rulesets/{id}`: the ruleset as stored.
fn read_ruleset(shared: &Shared, call: &Call<'_>, id: &str) -> Result<Response, Refused> {
    no_query(call)?;
    auth::rest_grant(shared, call.headers, Need::Read)?;
    let id = id.parse::<u64>().map_err(|_| not_found())?;
    let body = shared
        .state()
        .rulesets
        .iter()
        .find(|stored| stored.id == id)
        .map(|stored| ruleset_json(shared, stored))
        .ok_or_else(not_found)?;
    Ok(json(StatusCode::OK, &body))
}

/// `POST /repos/{owner}/{repo}/rulesets`: a ruleset of known targets, enforcement, rules and
/// actors, under a name no ruleset has.
fn create_ruleset(shared: &Shared, call: &Call<'_>) -> Result<Response, Refused> {
    no_query(call)?;
    auth::rest_grant(shared, call.headers, Need::Write("administration"))?;
    let body = object(call.body)?;
    only_keys(
        &body,
        &[
            "name",
            "target",
            "enforcement",
            "conditions",
            "rules",
            "bypass_actors",
        ],
    )?;
    let ruleset: Ruleset = serde_json::from_value(Value::Object(body))
        .map_err(|_| unprocessable("Invalid request"))?;
    let known = !matches!(ruleset.target, RulesetTarget::Other(_))
        && !matches!(ruleset.enforcement, Enforcement::Other(_))
        && !ruleset
            .rules
            .iter()
            .any(|rule| matches!(rule, Rule::Other(_)))
        && !ruleset.bypass_actors.iter().any(|actor| {
            matches!(actor.actor_type, ActorType::Other(_))
                || matches!(actor.bypass_mode, BypassMode::Other(_))
        });
    if !known || ruleset.name.is_empty() {
        return Err(unprocessable("Invalid request"));
    }
    let mut state = shared.state();
    if state
        .rulesets
        .iter()
        .any(|stored| stored.ruleset.name == ruleset.name)
    {
        return Err(unprocessable("Name must be unique"));
    }
    let id = state.rulesets.last().map_or(1, |last| last.id + 1);
    let stored = StoredRuleset { id, ruleset };
    let reply = ruleset_json(shared, &stored);
    state.rulesets.push(stored);
    state.writes += 1;
    Ok(json(StatusCode::CREATED, &reply))
}

/// `GET /repos/{owner}/{repo}/rules/branches/{branch}`: each rule of each ruleset whose
/// conditions take the branch.
async fn branch_rules(shared: &Shared, call: &Call<'_>, branch: &str) -> Result<Response, Refused> {
    let page = page(call, &[])?;
    auth::rest_grant(shared, call.headers, Need::Read)?;
    let name = format!("refs/heads/{branch}");
    let default = git::head_target(shared).await;
    let mut rules = Vec::new();
    if page == 1 {
        for stored in &shared.state().rulesets {
            let condition = &stored.ruleset.conditions.ref_name;
            let takes = |pattern: &String| ref_matches(pattern, &name, default.as_deref());
            if condition.include.iter().any(takes) && !condition.exclude.iter().any(takes) {
                for rule in &stored.ruleset.rules {
                    let mut item = serde_json::to_value(rule).unwrap_or(Value::Null);
                    item["ruleset_id"] = json!(stored.id);
                    item["ruleset_source_type"] = json!(REPOSITORY_SOURCE);
                    item["ruleset_source"] = json!(shared.full_name());
                    rules.push(item);
                }
            }
        }
    }
    Ok(json(StatusCode::OK, &Value::Array(rules)))
}

/// `POST /repos/{owner}/{repo}/pulls`: an open pull request from a head branch into a base
/// branch, both in the repository.
async fn open_pull(shared: &Shared, call: &Call<'_>) -> Result<Response, Refused> {
    no_query(call)?;
    auth::rest_grant(shared, call.headers, Need::Write("pull_requests"))?;
    let body = object(call.body)?;
    only_keys(
        &body,
        &[
            "title",
            "head",
            "base",
            "body",
            "draft",
            "maintainer_can_modify",
        ],
    )?;
    let title = body
        .get("title")
        .and_then(Value::as_str)
        .ok_or_else(|| unprocessable("title is required"))?;
    let head = body
        .get("head")
        .and_then(Value::as_str)
        .and_then(|head| head_branch(shared, head))
        .ok_or_else(|| unprocessable("head is not a branch of the repository"))?;
    let base = body
        .get("base")
        .and_then(Value::as_str)
        .ok_or_else(|| unprocessable("base is required"))?;
    if body.get("body").is_some_and(|text| !text.is_string())
        || body.get("draft").is_some_and(|draft| !draft.is_boolean())
        || body
            .get("maintainer_can_modify")
            .is_some_and(|flag| !flag.is_boolean())
    {
        return Err(unprocessable("Invalid request"));
    }
    let draft = body.get("draft").and_then(Value::as_bool).unwrap_or(false);
    for branch in [head, base] {
        if git::rev_parse(shared, &format!("refs/heads/{branch}^{{commit}}"))
            .await
            .is_none()
        {
            return Err(unprocessable("Validation Failed"));
        }
    }
    let mut state = shared.state();
    if state
        .pulls
        .iter()
        .any(|pull| pull.head == head && pull.base == base)
    {
        return Err(unprocessable("A pull request already exists"));
    }
    let pull = FakePull {
        number: state.pulls.len() as u64 + 1,
        head: head.to_owned(),
        base: base.to_owned(),
        title: title.to_owned(),
        draft,
    };
    let reply = pull_json(shared, &pull);
    state.pulls.push(pull);
    state.writes += 1;
    Ok(json(StatusCode::CREATED, &reply))
}

/// `GET /repos/{owner}/{repo}/pulls`: the pull requests, filtered by `state`, `head`
/// (`owner:branch`) and `base`.
fn list_pulls(shared: &Shared, call: &Call<'_>) -> Result<Response, Refused> {
    let page = page(call, &["state", "head", "base", "sort", "direction"])?;
    auth::rest_grant(shared, call.headers, Need::Read)?;
    let value = |key: &str| {
        call.query
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    };
    if !matches!(value("state"), None | Some("open" | "closed" | "all")) {
        return Err(unprocessable("state"));
    }
    let open = value("state") != Some("closed");
    let head = match value("head") {
        Some(head) => Some(head_branch(shared, head).ok_or_else(|| unprocessable("head"))?),
        None => None,
    };
    let base = value("base");
    let pulls: Vec<Value> = if page == 1 && open {
        shared
            .state()
            .pulls
            .iter()
            .filter(|pull| head.is_none_or(|head| pull.head == head))
            .filter(|pull| base.is_none_or(|base| pull.base == base))
            .map(|pull| pull_json(shared, pull))
            .collect()
    } else {
        Vec::new()
    };
    Ok(json(StatusCode::OK, &Value::Array(pulls)))
}

/// The branch a pull request's `head` names: `branch`, or `owner:branch` with the fake's owner.
fn head_branch<'a>(shared: &Shared, head: &'a str) -> Option<&'a str> {
    let branch = match head.split_once(':') {
        Some((owner, branch)) => owner
            .eq_ignore_ascii_case(&shared.owner)
            .then_some(branch)?,
        None => head,
    };
    (!branch.is_empty()).then_some(branch)
}

/// Whether the ref `name` matches the ruleset pattern `pattern`: `~ALL` takes every branch,
/// `~DEFAULT_BRANCH` the repository's `HEAD` target, and otherwise `*` matches within one path
/// segment and `**` across them.
fn ref_matches(pattern: &str, name: &str, default: Option<&str>) -> bool {
    match pattern {
        "~ALL" => true,
        "~DEFAULT_BRANCH" => default == Some(name),
        _ => glob(pattern.as_bytes(), name.as_bytes()),
    }
}

/// Whether `text` matches the glob `pattern`, `*` not crossing a `/` and `**` crossing any.
fn glob(pattern: &[u8], text: &[u8]) -> bool {
    match pattern {
        [] => text.is_empty(),
        [b'*', b'*', rest @ ..] => (0..=text.len()).any(|at| glob(rest, &text[at..])),
        [b'*', rest @ ..] => {
            for at in 0..=text.len() {
                if glob(rest, &text[at..]) {
                    return true;
                }
                if text.get(at) == Some(&b'/') {
                    break;
                }
            }
            false
        }
        [first, rest @ ..] => text.first() == Some(first) && glob(rest, &text[1..]),
    }
}

/// GitHub's JSON for a ref at a commit.
fn ref_json(name: &str, sha: &str) -> Value {
    json!({ "ref": name, "object": { "sha": sha, "type": "commit" } })
}

/// GitHub's JSON for a ruleset read by id: its body, its id and its source.
fn ruleset_json(shared: &Shared, stored: &StoredRuleset) -> Value {
    let mut body = serde_json::to_value(&stored.ruleset).unwrap_or(Value::Null);
    body["id"] = json!(stored.id);
    body["source_type"] = json!(REPOSITORY_SOURCE);
    body["source"] = json!(shared.full_name());
    body
}

/// GitHub's JSON for an open pull request.
fn pull_json(shared: &Shared, pull: &FakePull) -> Value {
    json!({
        "number": pull.number,
        "html_url": format!("{}/{}/pull/{}", shared.web_base, shared.full_name(), pull.number),
        "state": "open",
        "draft": pull.draft,
        "title": pull.title,
        "head": { "ref": pull.head, "label": format!("{}:{}", shared.owner, pull.head) },
        "base": { "ref": pull.base, "label": format!("{}:{}", shared.owner, pull.base) },
    })
}

/// GitHub's JSON for the fake's repository.
fn repository_json(shared: &Shared) -> Value {
    json!({
        "id": REPO_ID,
        "name": shared.repo,
        "full_name": shared.full_name(),
        "private": true,
    })
}

/// The page a paged list asks for: `per_page` from 1 to 100 and `page` from 1, each optional,
/// beside the keys in `extra`; any other key is 422.
fn page(call: &Call<'_>, extra: &[&str]) -> Result<u64, Refused> {
    let mut page = 1;
    for (key, value) in &call.query {
        match key.as_str() {
            "per_page" => {
                value
                    .parse::<u64>()
                    .ok()
                    .filter(|size| (1..=MAX_PER_PAGE).contains(size))
                    .ok_or_else(|| unprocessable("per_page"))?;
            }
            "page" => {
                page = value
                    .parse::<u64>()
                    .ok()
                    .filter(|page| *page >= 1)
                    .ok_or_else(|| unprocessable("page"))?;
            }
            key if extra.contains(&key) => {}
            _ => return Err(unprocessable("Unknown query parameter")),
        }
    }
    Ok(page)
}

/// Refuses a query string on an endpoint that takes none.
fn no_query(call: &Call<'_>) -> Result<(), Refused> {
    if call.query.is_empty() {
        Ok(())
    } else {
        Err(unprocessable("Unknown query parameter"))
    }
}

/// The request body as a JSON object; 400 when it is not JSON, 422 when it is not an object.
fn object(body: &[u8]) -> Result<Map<String, Value>, Refused> {
    match serde_json::from_slice::<Value>(body) {
        Ok(Value::Object(object)) => Ok(object),
        Ok(_) => Err(unprocessable("The body is not an object")),
        Err(_) => Err(Box::new(refuse(
            StatusCode::BAD_REQUEST,
            "Problems parsing JSON",
        ))),
    }
}

/// Refuses a body with a key outside `keys`.
fn only_keys(body: &Map<String, Value>, keys: &[&str]) -> Result<(), Refused> {
    if body.keys().all(|key| keys.contains(&key.as_str())) {
        Ok(())
    } else {
        Err(unprocessable("Invalid request"))
    }
}

/// `value` as an array; 422 otherwise.
fn array(value: &Value) -> Result<&Vec<Value>, Refused> {
    value
        .as_array()
        .ok_or_else(|| unprocessable("Invalid request"))
}

fn unprocessable(message: &str) -> Refused {
    Box::new(refuse(StatusCode::UNPROCESSABLE_ENTITY, message))
}

fn not_found() -> Refused {
    Box::new(refuse(StatusCode::NOT_FOUND, "Not Found"))
}

#[cfg(test)]
mod tests {
    use super::ref_matches;

    #[test]
    fn patterns_match_as_rulesets_do() {
        let change = "refs/heads/mintswarm-memory-change/**";
        assert!(ref_matches(
            change,
            "refs/heads/mintswarm-memory-change/0000",
            None
        ));
        assert!(ref_matches(
            change,
            "refs/heads/mintswarm-memory-change/a/b",
            None
        ));
        assert!(!ref_matches(change, "refs/heads/mintswarm-memories", None));
        assert!(ref_matches("refs/heads/*", "refs/heads/main", None));
        assert!(!ref_matches("refs/heads/*", "refs/heads/a/b", None));
        assert!(ref_matches("~ALL", "refs/heads/a/b", None));
        assert!(ref_matches(
            "~DEFAULT_BRANCH",
            "refs/heads/main",
            Some("refs/heads/main")
        ));
        assert!(!ref_matches(
            "~DEFAULT_BRANCH",
            "refs/heads/dev",
            Some("refs/heads/main")
        ));
    }
}
