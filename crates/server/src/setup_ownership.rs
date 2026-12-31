//! `mintswarm-server setup ownership`: the host operator chooses the installation's ownership
//! policy, `installation.ownership`, and on a first run records the first accepted state of the
//! config repository's default branch (design #634 §10.1).
//!
//! [`run`] resolves the settings file once with [`resolve`]: its real path, its text, the loaded
//! settings and the placement of the project whose first code repository is
//! `installation.config_repository`. It takes the operator from `USER`, else `LOGNAME`, builds the
//! keeper from the plane's store of secrets as `serve` does, within the request's store wait,
//! and runs [`session`] over the keeper's reads. Every refusal there exits [`REFUSED`] with one
//! stderr line, before any prompt.
//!
//! [`session`] goes in this order:
//!
//! 1. **The branch rules.** For the default branch, and for a separate settings branch, it
//!    prints the rules read from the branch's rulesets as the keeper, with a token that holds
//!    metadata read alone, and says that classic branch protection is not read, so the facts
//!    shown may be partial. Where the read fails, or gives no ruleset `pull_request` rule, it
//!    asks whether the branch requires Code Owners review and whether it dismisses stale
//!    approvals.
//! 2. **The policy.** It asks `changes`, `github` or `reviewed`, and under `reviewed` alone
//!    `bypass_by_owner`.
//! 3. **The owners.** With no accepted state of the default branch, it prints the config owners
//!    at the branch's head; with one, at its accepted commit. An empty list is allowed, with a
//!    warning that the bootstrap fallback stays in force.
//! 4. **The confirmation.** Only `yes` goes on; anything else, or the end of input, writes
//!    nothing. With no accepted state, it records the shown commit as the default branch's
//!    first accepted state, origin `onboarding`, under the project's accepted-state lock, unless
//!    a state was recorded meanwhile, or the settings file changed since it was read, when it
//!    writes nothing at all. It then writes `installation.ownership` into the settings file at
//!    its real path, every other line kept, unless the file changed since it was read again.
//!    With an accepted state, it records none.
//!
//! A write that fails after the state was recorded prints the block to add by hand; the row
//! holds the policy, which the recompute uses until `installation.ownership` is set. A running
//! `serve` reads the policy at start, so it must be restarted. Exit codes are 0 when written,
//! [`REFUSED`] before the first prompt and [`FAILED`] for a decline or any failure after it.

use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use mintswarm_config::{
    OwnershipSettings, PlaneConfig, StatedRules, load_plane_config, parse_yaml,
};
use mintswarm_core::accepted_states::{
    BranchRules, BranchRulesReads, KeeperOwnershipReads, OwnershipReads, Placement, PlacementReads,
    PlacementRules, RuleFacts, branch_rules, owners_at,
};
use mintswarm_core::app_keys::{AppKeyError, read_app_keys};
use mintswarm_core::auth_service::{Pool, host_pool};
use mintswarm_core::auth_store::accepted;
use mintswarm_core::availability::ownership::CONFIG_PATH;
use mintswarm_core::ext::{PgSecretStore, PgTx};
use mintswarm_core::plane;
use mintswarm_core::tracker::sources::token_sources_of;
use mintswarm_domain::auth::{
    AcceptanceOrigin, AcceptancePolicy, AcceptedBranch, AcceptedState, OwnershipChanges,
};
use mintswarm_domain::project::AppRole;
use mintswarm_domain::vcs::BranchName;
use mintswarm_github::{KeyStoreEnv, Tools};
use serde_json::{Value, json};

use crate::serve::{chain, load_keeper};
use crate::setup::{is_content, lines, replace};

/// The exit code of a refusal before the first prompt.
pub const REFUSED: u8 = 2;
/// The exit code of a decline, or of a failure after the first prompt.
pub const FAILED: u8 = 1;

/// The prefix of the command's stderr lines.
pub const PREFIX: &str = "mintswarm-server setup ownership: ";

/// What every refusal and failure that writes nothing ends with.
const NOTHING: &str = "nothing was written";

/// How long the keeper key's read waits between two tries while the database cannot be reached.
const STORE_INTERVAL: Duration = Duration::from_millis(100);

/// The top-level key the block goes under.
const INSTALLATION: &str = "installation";

/// The key of the block.
const OWNERSHIP: &str = "ownership";

/// What `setup ownership` is asked for, as given on the command line.
#[derive(Clone, Debug)]
pub struct Request {
    /// The plane's settings file, read and, once confirmed, rewritten.
    pub config: PathBuf,
    /// How long the keeper key's read in the store of secrets may take.
    pub store_wait: Duration,
}

/// A refusal of [`resolve`]: its one line, without [`PREFIX`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal(pub String);

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The settings file [`resolve`] found.
#[derive(Debug)]
pub struct Resolved {
    /// The file's real path, which the re-read and the write use.
    pub path: PathBuf,
    /// The file's text, as read from that path.
    pub text: String,
    /// The settings that text loads into.
    pub settings: PlaneConfig,
    /// The placement of the project whose first code repository is the config repository.
    pub placement: Placement,
}

/// Resolves `config` to its real path once, reads its text, loads the settings with `lookup`
/// and picks the project whose first code repository is `installation.config_repository`,
/// compared ignoring ASCII case.
///
/// # Errors
///
/// A [`Refusal`] naming the first check that failed, in that order.
pub fn resolve<L>(config: &Path, lookup: L) -> Result<Resolved, Refusal>
where
    L: Fn(&str) -> Option<OsString>,
{
    let path = fs::canonicalize(config).map_err(|error| {
        Refusal(format!(
            "cannot resolve {}: {error}; {NOTHING}",
            config.display()
        ))
    })?;
    let text = fs::read_to_string(&path).map_err(|error| {
        Refusal(format!(
            "cannot read {}: {error}; {NOTHING}",
            path.display()
        ))
    })?;
    let settings = load_plane_config(&text, &lookup).map_err(|error| {
        Refusal(format!(
            "cannot load {}: {error}; {NOTHING}",
            path.display()
        ))
    })?;
    let Some(repository) = settings.installation.config_repository.clone() else {
        return Err(Refusal(format!(
            "the settings give no installation.config_repository; {NOTHING}"
        )));
    };
    let placement = settings
        .projects
        .iter()
        .filter_map(Placement::of)
        .find(|placement| placement.repository.eq_ignore_ascii_case(&repository))
        .ok_or_else(|| {
            Refusal(format!(
                "no project's first code repository is {repository}; {NOTHING}"
            ))
        })?;
    Ok(Resolved {
        path,
        text,
        settings,
        placement,
    })
}

/// Runs `setup ownership` for `request`, with the environment read through `lookup`, as the
/// module doc describes: 0 when written, [`REFUSED`] with one stderr line before any prompt,
/// [`FAILED`] for a decline or a failure after the first prompt.
pub async fn run<L>(
    request: &Request,
    lookup: L,
    stdin: &mut dyn BufRead,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> u8
where
    L: Fn(&str) -> Option<OsString>,
{
    let resolved = match resolve(&request.config, &lookup) {
        Ok(resolved) => resolved,
        Err(refusal) => return refuse(stderr, &refusal.0, REFUSED),
    };
    let operator = ["USER", "LOGNAME"]
        .iter()
        .filter_map(|name| lookup(name))
        .map(|value| value.to_string_lossy().into_owned())
        .find(|value| !value.is_empty());
    let Some(operator) = operator else {
        return refuse(
            stderr,
            &format!("neither USER nor LOGNAME names the operator; {NOTHING}"),
            REFUSED,
        );
    };
    let settings = &resolved.settings;
    let store = match PgSecretStore::open(
        &settings.secret_store,
        &Tools::default(),
        KeyStoreEnv::from_process(),
    )
    .await
    {
        Ok(store) => store,
        Err(error) => {
            return refuse(
                stderr,
                &format!(
                    "cannot open the store of secrets: {}; {NOTHING}",
                    chain(&error)
                ),
                REFUSED,
            );
        }
    };
    let pool = match plane::database_config(&settings.database)
        .map_err(|error| chain(&error))
        .and_then(|database| host_pool(&database).map_err(|error| chain(&error)))
    {
        Ok(pool) => pool,
        Err(error) => {
            return refuse(
                stderr,
                &format!("cannot open the database: {error}; {NOTHING}"),
                REFUSED,
            );
        }
    };
    let reading = read_app_keys(
        &pool,
        &store,
        &settings.apps,
        &[AppRole::Keeper],
        STORE_INTERVAL,
        |_| {},
    );
    let Ok(mut keys) = tokio::time::timeout(request.store_wait, reading).await else {
        return refuse(
            stderr,
            &format!(
                "the store of secrets was not read within {} ms; {NOTHING}",
                request.store_wait.as_millis()
            ),
            REFUSED,
        );
    };
    let read = keys
        .remove(&AppRole::Keeper)
        .unwrap_or(Err(AppKeyError::Absent {
            role: AppRole::Keeper,
        }));
    let built = load_keeper(
        &settings.github.api,
        &settings.apps,
        read,
        token_sources_of(&settings.projects),
    )
    .map_err(|error| chain(&error))
    .and_then(|keeper| {
        keeper_reads(&settings.github.api, &keeper.tokens, &resolved.placement)
            .map_err(|error| chain(&error))
    });
    let (reads, rules) = match built {
        Ok(built) => built,
        Err(error) => {
            return refuse(
                stderr,
                &format!("cannot build the keeper: {error}; {NOTHING}"),
                REFUSED,
            );
        }
    };
    let inputs = Session {
        placement: &resolved.placement,
        reads: &reads,
        rules: &rules,
        pool: &pool,
        path: &resolved.path,
        text: &resolved.text,
        operator: &operator,
    };
    session(&inputs, stdin, stdout, stderr).await
}

/// The keeper's reads of `placement`'s repositories, one reader when they are the same.
fn keeper_reads(
    api: &str,
    tokens: &Arc<mintswarm_github::TokenClient>,
    placement: &Placement,
) -> Result<(PlacementReads, PlacementRules), mintswarm_github::ClientError> {
    let default = Arc::new(KeeperOwnershipReads::new(
        api,
        Arc::clone(tokens),
        &placement.repository,
    )?);
    let settings = if placement.settings_in_default_repository() {
        Arc::clone(&default)
    } else {
        Arc::new(KeeperOwnershipReads::new(
            api,
            Arc::clone(tokens),
            &placement.settings.repository,
        )?)
    };
    let reads = PlacementReads {
        default: Arc::clone(&default) as Arc<dyn OwnershipReads>,
        settings: Arc::clone(&settings) as Arc<dyn OwnershipReads>,
    };
    let rules = PlacementRules {
        default: default as Arc<dyn BranchRulesReads>,
        settings: settings as Arc<dyn BranchRulesReads>,
    };
    Ok((reads, rules))
}

/// What [`session`] works on.
pub struct Session<'a> {
    /// The config repository's project's placement.
    pub placement: &'a Placement,
    /// The ownership reads of its repositories.
    pub reads: &'a PlacementReads,
    /// The branch rules reads of its repositories.
    pub rules: &'a PlacementRules,
    /// The plane's database.
    pub pool: &'a Pool,
    /// The settings file's real path.
    pub path: &'a Path,
    /// The settings file's text, as read from that path.
    pub text: &'a str,
    /// The host operator, recorded as the onboarding's operator.
    pub operator: &'a str,
}

/// Runs the prompts and the writes of `inputs`, as the module doc describes, reading the
/// answers from `stdin`: 0 when written, [`REFUSED`] when the default branch's name cannot be
/// read, [`FAILED`] for a decline or a failure after the first prompt.
pub async fn session(
    inputs: &Session<'_>,
    stdin: &mut dyn BufRead,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> u8 {
    let placement = inputs.placement;
    let default_name = match inputs.reads.default.default_name().await {
        Ok(name) => name,
        Err(error) => return refuse(stderr, &format!("{error}; {NOTHING}"), REFUSED),
    };

    // 1. The branch rules.
    let Some(stated_default) = rules_of(
        &*inputs.rules.default,
        &default_name,
        &format!(
            "the default branch {default_name} of {}",
            placement.repository
        ),
        stdin,
        stdout,
    )
    .await
    else {
        return declined(stderr);
    };
    let stated_settings = if placement.settings_on_default_branch(&default_name) {
        None
    } else {
        let branch = &placement.settings.git_ref;
        let Some(stated) = rules_of(
            &*inputs.rules.settings,
            branch,
            &format!(
                "the settings branch {branch} of {}",
                placement.settings.repository
            ),
            stdin,
            stdout,
        )
        .await
        else {
            return declined(stderr);
        };
        stated
    };

    // 2. The policy.
    let Some(policy) = ask_policy(stdin, stdout) else {
        return declined(stderr);
    };
    let ownership = OwnershipSettings {
        policy,
        default_branch: stated_default,
        settings_branch: stated_settings,
    };

    // 3. The owners.
    let found = match find_default(inputs.pool, placement).await {
        Ok(found) => found,
        Err(error) => {
            return refuse(
                stderr,
                &format!("cannot read the accepted state: {error}; {NOTHING}"),
                FAILED,
            );
        }
    };
    let shown = match &found {
        Some(state) => state.commit.clone(),
        None => match inputs.reads.default.branch_head(&default_name).await {
            Ok(Some(head)) => head,
            Ok(None) => {
                return refuse(
                    stderr,
                    &format!("the default branch {default_name} has no head; {NOTHING}"),
                    FAILED,
                );
            }
            Err(error) => return refuse(stderr, &format!("{error}; {NOTHING}"), FAILED),
        },
    };
    let owners = match owners_at(&*inputs.reads.default, &shown, CONFIG_PATH).await {
        Ok(owners) => owners,
        Err(error) => return refuse(stderr, &format!("{error}; {NOTHING}"), FAILED),
    };
    match &found {
        Some(_) => say(
            stdout,
            &format!(
                "the default branch has an accepted state at {}: no state is recorded, and the \
                 policy applies from the next change on",
                shown.0
            ),
        ),
        None => say(
            stdout,
            &format!(
                "the default branch has no accepted state: its head {} becomes the first one",
                shown.0
            ),
        ),
    }
    let names: Vec<&str> = owners.iter().map(|login| login.0.as_str()).collect();
    say(
        stdout,
        &format!(
            "config owners of {CONFIG_PATH} at {}: {}",
            shown.0,
            if names.is_empty() {
                "none".to_owned()
            } else {
                names.join(", ")
            }
        ),
    );
    if names.is_empty() {
        say(
            stdout,
            "warning: with no config owner, the bootstrap fallback stays in force",
        );
    }

    // The edit, built before the confirmation.
    let block = ownership_yaml(&ownership);
    let edited = match insert_ownership(inputs.text, &ownership) {
        Ok(edited) => edited,
        Err(error) => {
            tell(
                stderr,
                &format!("cannot edit {}: {error}; {NOTHING}", inputs.path.display()),
            );
            by_hand(stdout, inputs.path, &block);
            return FAILED;
        }
    };
    say(stdout, "installation.ownership to write:");
    let _ = stdout.write_all(block.as_bytes());

    // 4. The confirmation.
    let question = match &found {
        Some(_) => format!(
            "write installation.ownership to {}, leaving the accepted states as they are? type \
             yes to confirm: ",
            inputs.path.display()
        ),
        None => format!(
            "write installation.ownership to {} and record {} as the default branch's first \
             accepted state? type yes to confirm: ",
            inputs.path.display(),
            shown.0
        ),
    };
    match ask(stdin, stdout, &question) {
        Some(answer) if answer.eq_ignore_ascii_case("yes") => {}
        _ => return declined(stderr),
    }

    let recorded = if found.is_none() {
        // A file changed during the prompts is caught before the record, so the record and the
        // write go together; `write_unchanged` covers the window between the two.
        if let Err(why) = unchanged(inputs.path, inputs.text) {
            tell(
                stderr,
                &format!("cannot write {}: {why}; {NOTHING}", inputs.path.display()),
            );
            by_hand(stdout, inputs.path, &block);
            return FAILED;
        }
        let state = AcceptedState {
            project: placement.project.clone(),
            branch: AcceptedBranch::Default,
            commit: shown.clone(),
            origin: AcceptanceOrigin::Onboarding {
                operator: inputs.operator.to_owned(),
            },
            policy,
            drift: None,
        };
        match record(inputs.pool, &state).await {
            Ok(Recorded::Recorded) => true,
            Ok(Recorded::Present(present)) => {
                return refuse(
                    stderr,
                    &format!(
                        "an accepted state was recorded meanwhile at {}; {NOTHING}",
                        present.commit.0
                    ),
                    FAILED,
                );
            }
            Err(error) => {
                return refuse(
                    stderr,
                    &format!("cannot record the accepted state: {error}; {NOTHING}"),
                    FAILED,
                );
            }
        }
    } else {
        false
    };

    if let Err(why) = write_unchanged(inputs.path, inputs.text, &edited) {
        tell(
            stderr,
            &format!("cannot write {}: {why}", inputs.path.display()),
        );
        if recorded {
            say(
                stdout,
                &format!(
                    "the accepted state at {} is recorded; its row holds the policy, which the \
                     recompute uses until installation.ownership is set",
                    shown.0
                ),
            );
        }
        by_hand(stdout, inputs.path, &block);
        return FAILED;
    }
    say(
        stdout,
        &format!("wrote installation.ownership to {}", inputs.path.display()),
    );
    if recorded {
        say(
            stdout,
            &format!(
                "recorded {} as the default branch's accepted state, origin onboarding, by {}",
                shown.0, inputs.operator
            ),
        );
    }
    say(stdout, "restart mintswarm-server serve to use the policy");
    0
}

/// Shows the rules of `branch`, read through `reads`, or, when they cannot be read, asks the
/// operator to state them: `Some(None)` when read, `Some(Some(stated))` when stated, `None` at
/// the end of input.
async fn rules_of(
    reads: &dyn BranchRulesReads,
    branch: &BranchName,
    label: &str,
    stdin: &mut dyn BufRead,
    stdout: &mut dyn Write,
) -> Option<Option<StatedRules>> {
    match branch_rules(reads, branch, None).await {
        BranchRules::Read(facts) | BranchRules::Stated(facts) => {
            say(
                stdout,
                &format!("{label}: read from its ruleset rules: {}", Facts(facts)),
            );
            say(
                stdout,
                "  classic branch protection is not read, so these facts may be partial",
            );
            Some(None)
        }
        BranchRules::Unreadable(why) => {
            say(
                stdout,
                &format!(
                    "{label}: its rules cannot be read ({why}), and classic branch protection is \
                     not read; state them"
                ),
            );
            let code_owner_review = ask_yes_no(
                stdin,
                stdout,
                &format!("does {branch} require Code Owners review? (yes/no): "),
            )?;
            let dismiss_stale_approvals = ask_yes_no(
                stdin,
                stdout,
                &format!("does {branch} dismiss stale approvals on a new push? (yes/no): "),
            )?;
            Some(Some(StatedRules {
                code_owner_review,
                dismiss_stale_approvals,
            }))
        }
    }
}

/// Two facts as a line shows them.
struct Facts(RuleFacts);

impl fmt::Display for Facts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let word = |fact: bool| if fact { "yes" } else { "no" };
        write!(
            f,
            "Code Owners review required: {}, stale approvals dismissed: {}",
            word(self.0.code_owner_review),
            word(self.0.dismiss_stale_approvals)
        )
    }
}

/// Asks `changes`, and under `reviewed` alone `bypass_by_owner`; `None` at the end of input.
fn ask_policy(stdin: &mut dyn BufRead, stdout: &mut dyn Write) -> Option<AcceptancePolicy> {
    let changes = loop {
        let answer = ask(
            stdin,
            stdout,
            "changes: github (GitHub's branch rules decide) or reviewed (a change counts once an \
             owner reviewed it)? [github]: ",
        )?;
        match answer.to_ascii_lowercase().as_str() {
            "" | "github" => break OwnershipChanges::Github,
            "reviewed" => break OwnershipChanges::Reviewed,
            _ => say(stdout, "answer github or reviewed"),
        }
    };
    let bypass_by_owner = match changes {
        OwnershipChanges::Github => false,
        OwnershipChanges::Reviewed => ask_yes_no(
            stdin,
            stdout,
            "bypass_by_owner: may an owner's own change count without another owner's review? \
             (yes/no): ",
        )?,
    };
    Some(AcceptancePolicy {
        changes,
        bypass_by_owner,
    })
}

/// Asks `question` until the answer is `yes` or `no`, in any ASCII case; `None` at the end of
/// input.
fn ask_yes_no(stdin: &mut dyn BufRead, stdout: &mut dyn Write, question: &str) -> Option<bool> {
    loop {
        let answer = ask(stdin, stdout, question)?;
        if answer.eq_ignore_ascii_case("yes") {
            return Some(true);
        }
        if answer.eq_ignore_ascii_case("no") {
            return Some(false);
        }
        say(stdout, "answer yes or no");
    }
}

/// Writes `question` and reads one line, trimmed; `None` at the end of input or when stdin
/// cannot be read.
fn ask(stdin: &mut dyn BufRead, stdout: &mut dyn Write, question: &str) -> Option<String> {
    let _ = write!(stdout, "{question}");
    let _ = stdout.flush();
    let mut line = String::new();
    match stdin.read_line(&mut line) {
        Ok(0) | Err(_) => None,
        Ok(_) => Some(line.trim().to_owned()),
    }
}

/// The default row of `placement`'s project, read in a transaction that is rolled back.
async fn find_default(pool: &Pool, placement: &Placement) -> Result<Option<AcceptedState>, String> {
    let tx = PgTx::begin(pool).await.map_err(|error| chain(&error))?;
    let found = accepted::find(&tx, &placement.project, AcceptedBranch::Default).await;
    // Nothing was written; a failed rollback closes the connection.
    let _ = tx.rollback().await;
    found.map_err(|error| chain(&error))
}

/// What [`record`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Recorded {
    /// The state was recorded.
    Recorded,
    /// A state of the branch was there already, and nothing was written.
    Present(AcceptedState),
}

/// Records `state` under its project's accepted-state lock, in one transaction, only when its
/// project and branch still have no state; a state found there is kept and given back.
///
/// # Errors
///
/// The store's error, in the plane's own words, when the transaction fails.
pub async fn record(pool: &Pool, state: &AcceptedState) -> Result<Recorded, String> {
    let tx = PgTx::begin(pool).await.map_err(|error| chain(&error))?;
    let written = async {
        accepted::lock(&tx, &state.project).await?;
        if let Some(present) = accepted::find(&tx, &state.project, state.branch).await? {
            return Ok(Some(present));
        }
        accepted::upsert(&tx, state).await?;
        Ok(None)
    }
    .await;
    match written {
        Ok(None) => {
            tx.commit().await.map_err(|error| chain(&error))?;
            Ok(Recorded::Recorded)
        }
        Ok(Some(present)) => {
            let _ = tx.rollback().await;
            Ok(Recorded::Present(present))
        }
        Err(error) => {
            let _ = tx.rollback().await;
            let error: mintswarm_core::auth_store::AuthStoreError = error;
            Err(chain(&error))
        }
    }
}

/// Writes `edited` to `path` when the file still holds `original`; otherwise, or when the
/// re-read or the write fails, says why and writes nothing.
fn write_unchanged(path: &Path, original: &str, edited: &str) -> Result<(), String> {
    unchanged(path, original)?;
    replace(path, edited).map_err(|error| error.to_string())
}

/// Reads `path` again and says why when it no longer holds `original`, or cannot be read.
fn unchanged(path: &Path, original: &str) -> Result<(), String> {
    let now = fs::read(path).map_err(|error| format!("cannot read it again: {error}"))?;
    if now != original.as_bytes() {
        return Err("it changed since it was read, and is left as it is".to_owned());
    }
    Ok(())
}

/// Prints `block` as the block to add to `path` by hand.
fn by_hand(stdout: &mut dyn Write, path: &Path, block: &str) {
    say(
        stdout,
        &format!("add this block to {} by hand:", path.display()),
    );
    let _ = stdout.write_all(block.as_bytes());
    let _ = stdout.flush();
}

/// Writes the decline's line and gives [`FAILED`].
fn declined(stderr: &mut dyn Write) -> u8 {
    refuse(stderr, "declined; nothing was written", FAILED)
}

/// Writes `line` and LF to `stdout`; a failed write cannot be reported anywhere better.
fn say(stdout: &mut dyn Write, line: &str) {
    let _ = writeln!(stdout, "{line}");
    let _ = stdout.flush();
}

/// Writes `line` as the command's one stderr line.
fn tell(stderr: &mut dyn Write, line: &str) {
    let line = format!("{PREFIX}{line}").replace(['\n', '\r'], " ");
    let _ = writeln!(stderr, "{line}");
}

/// Writes `line` as the command's line to `stderr` and gives `code`.
fn refuse(stderr: &mut dyn Write, line: &str, code: u8) -> u8 {
    tell(stderr, line);
    code
}

// ---------------------------------------------------------------------------------------------
// The edit of the settings text.

/// Why `installation.ownership` could not be edited into the settings text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum EditError {
    /// `installation` is written in flow style, or with a value on its own line.
    #[error(
        "installation is not a block mapping; rewrite it as `installation:` with one entry per line"
    )]
    NotBlock,
    /// The settings name `installation` more than once at the top level, or `ownership` more
    /// than once under it.
    #[error("installation, or ownership under it, appears more than once")]
    Repeated,
    /// The edited text does not read back as the original with only `installation.ownership`
    /// changed.
    #[error(
        "the edited settings do not read back as the original with only installation.ownership changed"
    )]
    Mismatch,
}

/// The `ownership` block's lines, its key indented by `indent` and each level below it by
/// `step`, each line ended with `ending`.
fn block_lines(ownership: &OwnershipSettings, indent: &str, step: &str, ending: &str) -> String {
    let child = format!("{indent}{step}");
    let grandchild = format!("{child}{step}");
    let leaf = format!("{grandchild}{step}");
    let mut text = format!("{indent}{OWNERSHIP}:{ending}");
    let changes = match ownership.policy.changes {
        OwnershipChanges::Github => "github",
        OwnershipChanges::Reviewed => "reviewed",
    };
    text.push_str(&format!("{child}changes: {changes}{ending}"));
    if ownership.policy.changes == OwnershipChanges::Reviewed {
        text.push_str(&format!(
            "{child}bypass_by_owner: {}{ending}",
            ownership.policy.bypass_by_owner
        ));
    }
    let stated = [
        ("default_branch", ownership.default_branch),
        ("settings_branch", ownership.settings_branch),
    ];
    if stated.iter().any(|(_, rules)| rules.is_some()) {
        text.push_str(&format!("{child}stated:{ending}"));
        for (key, rules) in stated {
            let Some(rules) = rules else {
                continue;
            };
            text.push_str(&format!("{grandchild}{key}:{ending}"));
            text.push_str(&format!(
                "{leaf}code_owner_review: {}{ending}",
                rules.code_owner_review
            ));
            text.push_str(&format!(
                "{leaf}dismiss_stale_approvals: {}{ending}",
                rules.dismiss_stale_approvals
            ));
        }
    }
    text
}

/// The block to add by hand: `installation:` with `ownership` under it.
pub fn ownership_yaml(ownership: &OwnershipSettings) -> String {
    format!(
        "{INSTALLATION}:\n{}",
        block_lines(ownership, "  ", "  ", "\n")
    )
}

/// The block as the settings read it back.
fn ownership_value(ownership: &OwnershipSettings) -> Value {
    let mut value = json!({
        "changes": match ownership.policy.changes {
            OwnershipChanges::Github => "github",
            OwnershipChanges::Reviewed => "reviewed",
        },
    });
    if ownership.policy.changes == OwnershipChanges::Reviewed {
        value["bypass_by_owner"] = json!(ownership.policy.bypass_by_owner);
    }
    let rules = |rules: StatedRules| {
        json!({
            "code_owner_review": rules.code_owner_review,
            "dismiss_stale_approvals": rules.dismiss_stale_approvals,
        })
    };
    let mut stated = serde_json::Map::new();
    if let Some(default) = ownership.default_branch {
        stated.insert("default_branch".to_owned(), rules(default));
    }
    if let Some(settings) = ownership.settings_branch {
        stated.insert("settings_branch".to_owned(), rules(settings));
    }
    if !stated.is_empty() {
        value["stated"] = Value::Object(stated);
    }
    value
}

/// What follows `key:` on its line when the line is that key at column 0.
fn key_rest<'a>(content: &'a str, key: &str) -> Option<&'a str> {
    let rest = content.strip_prefix(key)?.strip_prefix(':')?;
    (rest.is_empty() || rest.starts_with([' ', '\t'])).then_some(rest)
}

/// Whether `rest`, what follows a key's colon, holds an anchor alone, with an optional comment.
fn anchor_only(rest: &str) -> bool {
    let mut words = rest.split_whitespace();
    let Some(first) = words.next() else {
        return false;
    };
    first.starts_with('&') && words.next().is_none_or(|word| word.starts_with('#'))
}

/// The width of `content`'s indentation.
fn indent_of(content: &str) -> usize {
    content.len() - content.trim_start_matches([' ', '\t']).len()
}

/// `text` with `ownership` as the `ownership` entry of its block-style top-level `installation`
/// mapping, replacing the one there, or added as its last entry, or with a new `installation:`
/// at its end when it has none; every other line's bytes are kept. A value of only an anchor
/// counts as block style. The result is checked by reading it back: it must parse as the
/// original with only `installation.ownership` changed.
///
/// # Errors
///
/// [`EditError`] when `installation` is not in block style, is given twice or holds `ownership`
/// twice, or when the result does not read back as it should.
pub fn insert_ownership(text: &str, ownership: &OwnershipSettings) -> Result<String, EditError> {
    let lines = lines(text);
    let ending = match lines.first().map(|line| line.ending) {
        Some("\r\n") => "\r\n",
        _ => "\n",
    };
    let mut found = lines
        .iter()
        .enumerate()
        .filter_map(|(i, line)| key_rest(line.content, INSTALLATION).map(|rest| (i, rest)));
    let edited = match found.next() {
        None => {
            let mut edited = text.to_owned();
            if !edited.is_empty() && !edited.ends_with('\n') {
                edited.push_str(ending);
            }
            edited.push_str(INSTALLATION);
            edited.push(':');
            edited.push_str(ending);
            edited.push_str(&block_lines(ownership, "  ", "  ", ending));
            edited
        }
        Some((start, rest)) => {
            if found.next().is_some() {
                return Err(EditError::Repeated);
            }
            if is_content(rest) && !anchor_only(rest) {
                return Err(EditError::NotBlock);
            }
            let ending = match lines[start].ending {
                "" => ending,
                ending => ending,
            };
            let size = lines[start + 1..]
                .iter()
                .take_while(|line| {
                    !is_content(line.content) || line.content.starts_with([' ', '\t'])
                })
                .count();
            let body = start + 1..start + 1 + size;
            let first = lines[body.clone()]
                .iter()
                .position(|line| is_content(line.content))
                .map(|i| start + 1 + i);
            let last = lines[body.clone()]
                .iter()
                .rposition(|line| is_content(line.content))
                .map(|i| start + 1 + i);
            let (indent, replaced, after) = match (first, last) {
                (Some(first), Some(last)) => {
                    let width = indent_of(lines[first].content);
                    let indent = lines[first].content[..width].to_owned();
                    let children: Vec<usize> = body
                        .clone()
                        .filter(|&i| {
                            let content = lines[i].content;
                            is_content(content)
                                && indent_of(content) == width
                                && key_rest(&content[width..], OWNERSHIP).is_some()
                        })
                        .collect();
                    let replaced = match children.as_slice() {
                        [] => None,
                        [child] => {
                            let end = (child + 1..body.end)
                                .filter(|&i| is_content(lines[i].content))
                                .take_while(|&i| indent_of(lines[i].content) > width)
                                .last()
                                .unwrap_or(*child);
                            Some((*child, end))
                        }
                        _ => return Err(EditError::Repeated),
                    };
                    (indent, replaced, last)
                }
                _ => ("  ".to_owned(), None, start),
            };
            let block = block_lines(ownership, &indent, &indent, ending);
            let mut edited = String::with_capacity(text.len() + block.len() + 2);
            for (i, line) in lines.iter().enumerate() {
                match replaced {
                    Some((from, to)) if (from..=to).contains(&i) => {
                        if i == from {
                            edited.push_str(&block);
                        }
                        continue;
                    }
                    _ => {}
                }
                edited.push_str(line.content);
                edited.push_str(line.ending);
                if replaced.is_none() && i == after {
                    if line.ending.is_empty() {
                        edited.push_str(ending);
                    }
                    edited.push_str(&block);
                }
            }
            edited
        }
    };
    check_edit(text, &edited, ownership)?;
    Ok(edited)
}

/// Whether `edited` reads back as `original` with only `installation.ownership` set to
/// `ownership`.
fn check_edit(
    original: &str,
    edited: &str,
    ownership: &OwnershipSettings,
) -> Result<(), EditError> {
    let mut expected = parse_yaml(original).map_err(|_| EditError::Mismatch)?;
    if expected.is_null() {
        expected = json!({});
    }
    let root = expected.as_object_mut().ok_or(EditError::Mismatch)?;
    let installation = root.entry(INSTALLATION).or_insert_with(|| json!({}));
    if installation.is_null() {
        *installation = json!({});
    }
    let installation = installation.as_object_mut().ok_or(EditError::Mismatch)?;
    installation.insert(OWNERSHIP.to_owned(), ownership_value(ownership));
    let read = parse_yaml(edited).map_err(|_| EditError::Mismatch)?;
    if read == expected {
        Ok(())
    } else {
        Err(EditError::Mismatch)
    }
}
