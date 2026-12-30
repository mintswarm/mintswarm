//! A fake GitHub for the `project fields` tests, routing by method and path: repositories with
//! their owner's type and fork parent, one head commit for every branch whose files are served
//! from the contents and tree reads, an organisation's issue fields that creates and option
//! adds change, the rules of a branch, labels, and an installation and its token for the App
//! reads. Every request is recorded, and one no route answers is a 404 recorded as such.

#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, PoisonError};

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

/// The one head commit of every branch.
pub const HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

/// One request the fake saw.
#[derive(Clone, Debug)]
pub struct Seen {
    /// Its method.
    pub method: Method,
    /// Its path and query.
    pub path: String,
    /// Its body, as JSON, `Null` for none.
    pub body: Value,
    /// Whether a route answered it.
    pub routed: bool,
}

/// A repository the fake serves.
#[derive(Clone, Debug)]
pub struct Repo {
    /// Its owner's type, `Organization` or `User`.
    pub owner_type: String,
    /// The fork parent's `owner/name`, when it is a fork.
    pub parent: Option<String>,
    /// Its files at [`HEAD`], by path.
    pub files: BTreeMap<String, String>,
    /// The rules of every branch, as `rules/branches` answers them.
    pub rules: Vec<Value>,
    /// Its labels.
    pub labels: Vec<String>,
    /// Whether it has issues enabled.
    pub has_issues: bool,
    /// Whether the Apps' installation covers it; its installation read is a 404 otherwise.
    pub installed: bool,
}

impl Default for Repo {
    fn default() -> Self {
        Self {
            owner_type: "Organization".to_owned(),
            parent: None,
            files: BTreeMap::new(),
            rules: Vec::new(),
            labels: Vec::new(),
            has_issues: true,
            installed: true,
        }
    }
}

/// An issue field of an organisation.
#[derive(Clone, Debug)]
pub struct Field {
    pub id: u64,
    pub name: String,
    pub data_type: String,
    pub options: Vec<(u64, String)>,
}

/// How a create of a field is answered instead of making it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CreateAnswer {
    /// A 403, making nothing.
    Forbidden,
    /// A 422, after making the field as asked.
    UnprocessableMade,
    /// A 422, making nothing.
    Unprocessable,
}

#[derive(Default)]
struct World {
    repos: BTreeMap<String, Repo>,
    fields: BTreeMap<String, Vec<Field>>,
    creates: BTreeMap<String, CreateAnswer>,
    next_id: u64,
    trees: BTreeMap<String, (String, String)>,
    seen: Vec<Seen>,
}

/// The fake, its world shared with the server it runs.
#[derive(Clone)]
pub struct Fake {
    world: Arc<Mutex<World>>,
    url: String,
}

impl Fake {
    /// Starts the fake on a loopback port, on a runtime of its own that lives as long as the
    /// test process.
    pub fn start() -> Self {
        let world = Arc::new(Mutex::new(World {
            next_id: 1000,
            ..World::default()
        }));
        let (sent, url) = std::sync::mpsc::channel();
        let shared = Arc::clone(&world);
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("the fake's runtime starts");
            runtime.block_on(async move {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                    .await
                    .expect("the fake binds");
                let address = listener.local_addr().expect("the fake's address");
                sent.send(format!("http://{address}"))
                    .expect("the address is sent");
                let app = Router::new().fallback(handle).with_state(shared);
                axum::serve(listener, app).await.expect("the fake serves");
            });
        });
        let url = url.recv().expect("the fake's address");
        Self { world, url }
    }

    /// The fake's base URL, which `--github-api` is given.
    pub fn url(&self) -> &str {
        &self.url
    }

    fn with<T>(&self, change: impl FnOnce(&mut World) -> T) -> T {
        change(&mut self.world.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// Serves `repo` as `owner/name`.
    pub fn repo(&self, locator: &str, repo: Repo) {
        self.with(|world| world.repos.insert(locator.to_owned(), repo));
    }

    /// Changes the served repository `locator`.
    pub fn change_repo(&self, locator: &str, change: impl FnOnce(&mut Repo)) {
        self.with(|world| change(world.repos.get_mut(locator).expect("a served repository")));
    }

    /// Gives the organisation `org` a single-select field `name` with `options`, numbered from
    /// the next id; its id.
    pub fn field(&self, org: &str, name: &str, options: &[&str]) -> u64 {
        self.with(|world| {
            let id = next(world);
            let options = options
                .iter()
                .map(|option| (next(world), (*option).to_owned()))
                .collect();
            world.fields.entry(org.to_owned()).or_default().push(Field {
                id,
                name: name.to_owned(),
                data_type: "single_select".to_owned(),
                options,
            });
            id
        })
    }

    /// Renames option `from` of the field `field` of `org` to `to`, keeping its id.
    pub fn rename_option(&self, org: &str, field: &str, from: &str, to: &str) {
        self.with(|world| {
            for option in &mut world
                .fields
                .get_mut(org)
                .and_then(|fields| fields.iter_mut().find(|f| f.name == field))
                .expect("a field")
                .options
            {
                if option.1 == from {
                    option.1 = to.to_owned();
                }
            }
        });
    }

    /// The fields of `org`.
    pub fn fields(&self, org: &str) -> Vec<Field> {
        self.with(|world| world.fields.get(org).cloned().unwrap_or_default())
    }

    /// Answers a create of the field `name` with `answer`.
    pub fn answer_create(&self, name: &str, answer: CreateAnswer) {
        self.with(|world| world.creates.insert(name.to_owned(), answer));
    }

    /// Every request so far.
    pub fn seen(&self) -> Vec<Seen> {
        self.with(|world| world.seen.clone())
    }

    /// Every request so far that is neither a `GET` nor a GraphQL query: a `/graphql` request
    /// counts as a write only when its `query`, trimmed, starts with `mutation`.
    pub fn writes(&self) -> Vec<Seen> {
        self.seen()
            .into_iter()
            .filter(|seen| seen.method != Method::GET && !is_graphql_query(seen))
            .collect()
    }

    /// Forgets the requests so far.
    pub fn forget(&self) {
        self.with(|world| world.seen.clear());
    }
}

/// Whether `seen` is a GraphQL query: a `/graphql` request whose `query` is not a mutation.
fn is_graphql_query(seen: &Seen) -> bool {
    seen.path == "/graphql"
        && seen
            .body
            .get("query")
            .and_then(Value::as_str)
            .is_some_and(|query| !query.trim_start().starts_with("mutation"))
}

fn next(world: &mut World) -> u64 {
    world.next_id += 1;
    world.next_id
}

async fn handle(
    State(world): State<Arc<Mutex<World>>>,
    method: Method,
    uri: Uri,
    body: Bytes,
) -> Response {
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let mut world = world.lock().unwrap_or_else(PoisonError::into_inner);
    let path = uri.path().to_owned();
    let query = uri.query().unwrap_or_default().to_owned();
    let answer = route(&mut world, &method, &path, &query, &body);
    world.seen.push(Seen {
        method,
        path: uri
            .path_and_query()
            .map_or(path, |whole| whole.as_str().to_owned()),
        body,
        routed: answer.is_some(),
    });
    match answer {
        Some((status, value)) => (status, axum::Json(value)).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            axum::Json(json!({"message": "Not Found"})),
        )
            .into_response(),
    }
}

fn page(query: &str) -> usize {
    query
        .split('&')
        .find_map(|pair| pair.strip_prefix("page="))
        .and_then(|page| page.parse().ok())
        .unwrap_or(1)
}

fn field_json(field: &Field) -> Value {
    json!({
        "id": field.id,
        "name": field.name,
        "data_type": field.data_type,
        "options": field.options.iter().map(|(id, name)| json!({"id": id, "name": name})).collect::<Vec<_>>(),
    })
}

type Answer = Option<(StatusCode, Value)>;

fn route(world: &mut World, method: &Method, path: &str, query: &str, body: &Value) -> Answer {
    let segments: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    match (method.as_str(), segments.as_slice()) {
        ("POST", ["app", "installations", _, "access_tokens"]) => Some((
            StatusCode::CREATED,
            json!({
                "token": "ghs_fakeinstallationtoken",
                "expires_at": "2099-01-01T00:00:00Z",
                "repositories": body
                    .get("repositories")
                    .and_then(Value::as_array)
                    .map(|names| names
                        .iter()
                        .filter_map(Value::as_str)
                        .map(|name| json!({"full_name": format!("{ORG}/{name}")}))
                        .collect::<Vec<_>>()),
                "permissions": {
                    "contents": "write", "issues": "write", "metadata": "read",
                    "pull_requests": "write", "checks": "write", "administration": "read",
                    "members": "read", "organization_administration": "read"
                }
            }),
        )),
        ("GET", ["orgs", org, "issue-fields"]) => {
            let fields = world.fields.get(*org).cloned().unwrap_or_default();
            let page = page(query);
            let listed: Vec<Value> = if page == 1 {
                fields.iter().map(field_json).collect()
            } else {
                Vec::new()
            };
            Some((StatusCode::OK, Value::Array(listed)))
        }
        ("GET", ["orgs", org, "issue-fields", id]) => {
            let field = world
                .fields
                .get(*org)
                .and_then(|fields| fields.iter().find(|field| id.parse() == Ok(field.id)))?;
            Some((StatusCode::OK, field_json(field)))
        }
        ("POST", ["orgs", org, "issue-fields"]) => create(world, org, body),
        ("PATCH", ["orgs", org, "issue-fields", id]) => {
            let id: u64 = id.parse().ok()?;
            let mut fresh = Vec::new();
            for option in body.get("options")?.as_array()? {
                let name = option.get("name")?.as_str()?.to_owned();
                match option.get("id").and_then(Value::as_u64) {
                    Some(id) => fresh.push((id, name)),
                    None => {
                        let id = next(world);
                        fresh.push((id, name));
                    }
                }
            }
            let field = world
                .fields
                .get_mut(*org)?
                .iter_mut()
                .find(|field| field.id == id)?;
            field.options = fresh;
            Some((StatusCode::OK, field_json(field)))
        }
        ("POST", ["graphql"]) => graphql(world, body),
        ("GET", ["orgs", _, "issue-types"]) => {
            let listed = if page(query) == 1 {
                json!([{"name": "Design"}, {"name": "Plan"}, {"name": "Task"}])
            } else {
                json!([])
            };
            Some((StatusCode::OK, listed))
        }
        ("GET", ["repos", owner, name, rest @ ..]) => {
            let locator = format!("{owner}/{name}");
            let repo = world.repos.get(&locator)?.clone();
            repo_route(world, &locator, owner, &repo, rest, query)
        }
        _ => None,
    }
}

/// A GraphQL query: `repository.issueFields`, the fields of the repository's organisation, in
/// one page, a served repository's owner taken as its organisation.
fn graphql(world: &World, body: &Value) -> Answer {
    let query = body.get("query")?.as_str()?;
    if !query.contains("issueFields") {
        return None;
    }
    let variables = body.get("variables")?;
    let owner = variables.get("owner")?.as_str()?;
    let repo = variables.get("repo")?.as_str()?;
    if !world.repos.contains_key(&format!("{owner}/{repo}")) {
        return Some((StatusCode::OK, json!({"data": {"repository": null}})));
    }
    let nodes: Vec<Value> = world
        .fields
        .get(owner)
        .into_iter()
        .flatten()
        .map(|field| {
            let typename = if field.data_type == "text" {
                "IssueFieldText"
            } else {
                "IssueFieldSingleSelect"
            };
            json!({
                "__typename": typename,
                "fullDatabaseId": field.id.to_string(),
                "name": field.name,
                "options": field.options.iter()
                    .map(|(id, name)| json!({"databaseId": id, "name": name}))
                    .collect::<Vec<_>>(),
            })
        })
        .collect();
    Some((
        StatusCode::OK,
        json!({"data": {"repository": {"issueFields": {
            "pageInfo": {"hasNextPage": false, "endCursor": null},
            "nodes": nodes,
        }}}}),
    ))
}

fn create(world: &mut World, org: &str, body: &Value) -> Answer {
    let name = body.get("name")?.as_str()?.to_owned();
    let answer = world.creates.get(&name).copied();
    if answer == Some(CreateAnswer::Forbidden) {
        return Some((StatusCode::FORBIDDEN, json!({"message": "Forbidden"})));
    }
    if answer == Some(CreateAnswer::Unprocessable) {
        return Some((
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({"message": "Validation Failed"}),
        ));
    }
    let id = next(world);
    let mut options = Vec::new();
    for option in body
        .get("options")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
    {
        let option = option.get("name")?.as_str()?.to_owned();
        options.push((next(world), option));
    }
    let field = Field {
        id,
        name,
        data_type: body.get("data_type")?.as_str()?.to_owned(),
        options,
    };
    let made = field_json(&field);
    world.fields.entry(org.to_owned()).or_default().push(field);
    if answer == Some(CreateAnswer::UnprocessableMade) {
        return Some((
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({"message": "Validation Failed"}),
        ));
    }
    Some((StatusCode::CREATED, made))
}

fn repo_route(
    world: &mut World,
    locator: &str,
    owner: &str,
    repo: &Repo,
    rest: &[&str],
    query: &str,
) -> Answer {
    match rest {
        [] => {
            let mut body = json!({
                "full_name": locator,
                "owner": {"login": owner, "type": repo.owner_type},
                "has_issues": repo.has_issues,
                "default_branch": "main",
                "private": false,
                "fork": repo.parent.is_some(),
            });
            if let Some(parent) = &repo.parent {
                body["parent"] = json!({"full_name": parent});
            }
            Some((StatusCode::OK, body))
        }
        ["installation"] if !repo.installed => None,
        ["installation"] => Some((
            StatusCode::OK,
            json!({"id": 4242, "account": {"login": owner}, "app_id": 2, "permissions": {
                "contents": "write", "issues": "write", "metadata": "read"
            }}),
        )),
        ["branches", branch @ ..] => Some((
            StatusCode::OK,
            json!({"name": branch.join("/"), "commit": {"sha": HEAD}}),
        )),
        ["commits", sha] => Some((
            StatusCode::OK,
            json!({"sha": sha, "commit": {"tree": {"sha": HEAD}}}),
        )),
        ["git", "trees", sha] => tree(world, locator, repo, sha, query.contains("recursive=1")),
        ["contents", path @ ..] => {
            let text = repo.files.get(&path.join("/"))?;
            Some((
                StatusCode::OK,
                json!({
                    "type": "file",
                    "encoding": "base64",
                    "size": text.len(),
                    "content": base64(text.as_bytes()),
                    "path": path.join("/"),
                }),
            ))
        }
        ["labels"] => {
            let listed: Vec<Value> = if page(query) == 1 {
                repo.labels
                    .iter()
                    .map(|name| json!({"name": name, "color": "ededed"}))
                    .collect()
            } else {
                Vec::new()
            };
            Some((StatusCode::OK, Value::Array(listed)))
        }
        ["rules", "branches", ..] => {
            let listed = if page(query) == 1 {
                repo.rules.clone()
            } else {
                Vec::new()
            };
            Some((StatusCode::OK, Value::Array(listed)))
        }
        ["issues"] => Some((StatusCode::OK, json!([]))),
        _ => None,
    }
}

/// The tree `sha` of `locator`: the head commit's root, or a directory a listing of it named.
fn tree(world: &mut World, locator: &str, repo: &Repo, sha: &str, recursive: bool) -> Answer {
    let prefix = if sha == HEAD {
        String::new()
    } else {
        let (at, prefix) = world.trees.get(sha)?.clone();
        if at != locator {
            return None;
        }
        prefix
    };
    let mut entries = Vec::new();
    let mut dirs = BTreeSet::new();
    for path in repo.files.keys() {
        let Some(below) = path.strip_prefix(&prefix) else {
            continue;
        };
        if recursive {
            entries.push(json!({"path": below, "type": "blob", "mode": "100644", "sha": HEAD}));
            continue;
        }
        match below.split_once('/') {
            None => {
                entries.push(json!({"path": below, "type": "blob", "mode": "100644", "sha": HEAD}));
            }
            Some((dir, _)) => {
                dirs.insert(dir.to_owned());
            }
        }
    }
    for dir in dirs {
        let id = format!("{:040x}", world.trees.len() + 1);
        world
            .trees
            .insert(id.clone(), (locator.to_owned(), format!("{prefix}{dir}/")));
        entries.push(json!({"path": dir, "type": "tree", "mode": "040000", "sha": id}));
    }
    Some((
        StatusCode::OK,
        json!({"sha": sha, "truncated": false, "tree": entries}),
    ))
}

/// The standard base64 of `bytes`, padded.
fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for (index, shift) in [18, 12, 6, 0].into_iter().enumerate() {
            if index <= chunk.len() {
                out.push(char::from(ALPHABET[((n >> shift) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// The project's one repository: its code repository, tracker and both locations.
pub const REPO: &str = "acme/widgets";
/// The project's tracker key, and its code repository's.
pub const TRACKER: &str = "acme--widgets";
/// The organisation that owns [`REPO`] and its issue fields.
pub const ORG: &str = "acme";
/// The operator's token, as the token file holds it.
pub const OPERATOR_TOKEN: &str = "ghp_operatorTokenForTheTests";

/// The settings document at the settings location.
pub const SETTINGS: &str = "pipeline:\n  plan:\n    approval:\n      mode: human\n  plan-review: { max_rounds: 3 }\n  design-review: { max_rounds: 3 }\n  decomposition-review: { max_rounds: 3 }\n  review: { max_rounds: 5 }\n  landing:\n    mode: human\n    footprint: { lines_factor: 1.5 }\n";

/// The size options of the mapping, in its order.
pub const SIZES: [&str; 8] = ["XS", "S", "M", "L", "XL", "2XL", "3XL", "4XL"];
/// The priority options of the mapping, in its order.
pub const PRIORITIES: [&str; 4] = ["Urgent", "High", "Medium", "Low"];

/// The `size` entry of a mapping shaped like this repository's `tracker.fields.size`, on
/// `source` (`field` or `labels`).
pub fn size_entry(source: &str) -> String {
    let options: String = SIZES
        .iter()
        .map(|name| format!("      \"{name}\": {{ range: \"{name}\" }}\n"))
        .collect();
    format!(
        "  size:\n    source: {source}\n    field: Effort\n    label: \"effort:{{option}}\"\n    \
         default: M\n    options:\n{options}      Low: {{ range: XS-S, write: false }}\n      \
         Medium: {{ range: M-L, write: false }}\n      High: {{ range: XL-4XL, write: false, \
         reads_as: 2XL }}\n"
    )
}

/// The `priority` entry of a mapping shaped like this repository's
/// `tracker.fields.priority`, on `source`.
pub fn priority_entry(source: &str) -> String {
    let options: String = PRIORITIES
        .iter()
        .map(|name| {
            format!(
                "      {name}: {{ range: {}, write: false }}\n",
                name.to_lowercase()
            )
        })
        .collect();
    format!(
        "  priority:\n    source: {source}\n    field: Priority\n    label: \
         \"priority:{{option}}\"\n    default: medium\n    options:\n{options}"
    )
}

/// The kinds, on the organisation's issue types, and the state, on labels, that a tracking
/// tracker's mapping needs.
pub const TRACKING: &str = "kinds:\n  source: issue_types\n  design: { issue_type: Design }\n  \
     plan: { issue_type: Plan }\n  implementation: { issue_type: Task }\nstate:\n  source: labels\n  \
     label: \"msw-state:{option}\"\n  status: off\n  options:\n    - { name: none }\n    \
     - { name: queued }\n    - { name: blocked }\n    - { name: planning }\n    \
     - { name: awaiting approval }\n    - { name: implementing }\n    - { name: in review }\n    \
     - { name: awaiting merge }\n    - { name: escalated }\n    - { name: done }\n";

/// A mapping with the `fields` entries `entries`.
pub fn mapping(entries: &[String]) -> String {
    format!("fields:\n{}", entries.concat())
}

/// A CODEOWNERS file owning everything.
pub const CODEOWNERS: &str = "* @acme/maintainers\n";

/// The project's repository on the fake, its settings location holding `mapping`, and the
/// definitions location at `main`.
pub fn widgets(mapping: &str) -> Repo {
    let mut files = BTreeMap::new();
    files.insert("settings.yaml".to_owned(), SETTINGS.to_owned());
    files.insert("mappings/default.yaml".to_owned(), mapping.to_owned());
    files.insert(".mintswarm/definitions.yaml".to_owned(), "{}\n".to_owned());
    files.insert(
        ".mintswarm/repositories/acme--widgets.yaml".to_owned(),
        "components:\n  api:\n    paths: [\"api/**\"]\n".to_owned(),
    );
    files.insert(".github/CODEOWNERS".to_owned(), CODEOWNERS.to_owned());
    Repo {
        files,
        ..Repo::default()
    }
}

/// Writes under `dir` the plane's settings `mintswarm.yaml`, whose database is at `url` and
/// whose `extra` keys follow, with its one project on [`REPO`], settings on
/// `settings_ref`, and the operator's token file `token`; gives their paths.
pub fn put_settings(
    dir: &std::path::Path,
    url: &str,
    settings_ref: &str,
    extra: &str,
) -> (std::path::PathBuf, std::path::PathBuf) {
    let text = format!(
        "listen: 127.0.0.1:8080\n\
         database:\n  url: \"{url}\"\n\
         secret_store:\n  key:\n    store: file\n    service: mintswarm-secret-store\n    \
         account: plane\n\
         {extra}\
         projects:\n  - project_id: widgets\n    repositories:\n      - repo_key: {TRACKER}\n        \
         repo: {REPO}\n        work_branch: main\n    trackers:\n      - tracker_key: {TRACKER}\n        \
         repo: {REPO}\n        mapping: default\n    locations:\n      definitions:\n        \
         repo: {REPO}\n        ref: main\n        path: .mintswarm\n      settings:\n        \
         repo: {REPO}\n        ref: {settings_ref}\n        path: ''\n    \
         decision_tracker: {TRACKER}\n"
    );
    let config = dir.join("mintswarm.yaml");
    std::fs::write(&config, text).expect("the settings are written");
    let token = dir.join("operator-token");
    std::fs::write(&token, format!("  {OPERATOR_TOKEN}\n")).expect("the token is written");
    (config, token)
}

/// Runs the built binary in `dir` with `args`, only `PATH` and `vars` in its environment: its
/// exit code, stdout and stderr.
pub fn run_in(
    dir: &std::path::Path,
    args: &[&str],
    vars: &[(&str, &str)],
) -> (Option<i32>, String, String) {
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_mintswarm-server"));
    command.current_dir(dir).args(args).env_clear();
    if let Some(path) = std::env::var_os("PATH") {
        command.env("PATH", path);
    }
    for (name, value) in vars {
        command.env(name, value);
    }
    let output = command
        .stdin(std::process::Stdio::null())
        .output()
        .expect("mintswarm-server runs");
    (
        output.status.code(),
        String::from_utf8(output.stdout).expect("stdout is UTF-8"),
        String::from_utf8(output.stderr).expect("stderr is UTF-8"),
    )
}
