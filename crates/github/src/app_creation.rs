//! The one model of the manifest flow's creation steps, which every tool that creates or recovers
//! a GitHub App renders in the same words: `mintswarm-server setup apps` in-process, and the
//! dogfood `store-credentials.sh create` through `mintswarm-server setup app-report`.
//!
//! Each [`Step`] reports a [`State`]: done, waiting, or failed with an [`Outcome`] from the step's
//! closed set ([`Step::outcomes`]). A tool gives a [`Report`] only [`Facts`]: names, ids, URLs,
//! paths, statuses and commands, never a secret. [`Report::lines`] owns every text:
//!
//! - a failed report has four lines, `STEP: failed: REASON`, then `on GitHub: …` (what exists
//!   there), `here: …` (what is stored locally) and `next: …` (the next safe action);
//! - a done or waiting report has one line, `STEP: done: …` or `STEP: waiting: …`, and a second
//!   `next: …` line where the tool must give an instruction.
//!
//! Every step also has the outcome `stopped`, for a signal or the end of input, except
//! `redirect`, whose `no-redirect` covers it. [`Step::parse`] and [`State::parse`] read the ids
//! [`Step::id`] and [`State::id`] give. [`differences`] lists the permissions and events GitHub
//! created that differ from a manifest's.

use std::fmt;

use crate::app_manifest::AppPermissions;

/// GitHub's web address when a report is given none.
pub const DEFAULT_WEB: &str = "https://github.com";

/// One step of creating or recovering a GitHub App through the manifest flow.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Step {
    /// The manifest, checked against the role's spec before the page.
    Manifest,
    /// The key store: checked before the page, written after the conversion.
    KeyStore,
    /// The settings or role config: their insertion checked before the page, written last.
    Settings,
    /// The App's name, checked with `GET /apps/NAME` before the page.
    Name,
    /// The page that posts the manifest to GitHub.
    Page,
    /// GitHub's form, where the person confirms the App.
    Form,
    /// GitHub's redirect, which carries the code.
    Redirect,
    /// The code's check, before it is sent.
    Code,
    /// The code's one conversion into the App's credentials.
    Conversion,
    /// The permissions and events GitHub created, compared with the manifest's.
    Permissions,
    /// The App's bot user lookup, for the roles that record it.
    BotUser,
    /// The recovery's check of the key with `GET /app`.
    AppKey,
    /// The recovery's webhook secret, set with `PATCH /app/hook/config`.
    WebhookSecret,
}

/// Every step, in the order a run meets them.
pub const STEPS: [Step; 13] = [
    Step::Manifest,
    Step::KeyStore,
    Step::Settings,
    Step::Name,
    Step::Page,
    Step::Form,
    Step::Redirect,
    Step::Code,
    Step::Conversion,
    Step::Permissions,
    Step::BotUser,
    Step::AppKey,
    Step::WebhookSecret,
];

impl Step {
    /// The step's id, as reports and `setup app-report` spell it.
    pub fn id(self) -> &'static str {
        match self {
            Self::Manifest => "manifest",
            Self::KeyStore => "key-store",
            Self::Settings => "settings",
            Self::Name => "name",
            Self::Page => "page",
            Self::Form => "form",
            Self::Redirect => "redirect",
            Self::Code => "code",
            Self::Conversion => "conversion",
            Self::Permissions => "permissions",
            Self::BotUser => "bot-user",
            Self::AppKey => "app-key",
            Self::WebhookSecret => "webhook-secret",
        }
    }

    /// The step whose id is `id`.
    pub fn parse(id: &str) -> Option<Self> {
        STEPS.into_iter().find(|step| step.id() == id)
    }

    /// The outcomes a failure of the step can have.
    pub fn outcomes(self) -> &'static [Outcome] {
        use Outcome::{
            Differ, Invalid, Malformed, MalformedAnswer, NoKey, NoRedirect, NotFound,
            NotInsertable, NotServed, OtherApp, Refused, Spent, Stopped, Taken, Unavailable,
            Uncompared, Unreachable, WriteFailed,
        };
        match self {
            Self::Manifest => &[Invalid, Stopped],
            Self::KeyStore => &[Unavailable, WriteFailed, Stopped],
            Self::Settings => &[NotInsertable, WriteFailed, Stopped],
            Self::Name => &[Taken, Stopped],
            Self::Page => &[NotServed, Stopped],
            Self::Form => &[Stopped],
            Self::Redirect => &[NoRedirect],
            Self::Code => &[Malformed, Stopped],
            Self::Conversion => &[
                Spent,
                Refused,
                Unreachable,
                MalformedAnswer,
                OtherApp,
                Stopped,
            ],
            Self::Permissions => &[Differ, Uncompared, Stopped],
            Self::BotUser => &[NotFound, Stopped],
            Self::AppKey => &[
                Refused,
                Unreachable,
                MalformedAnswer,
                OtherApp,
                NoKey,
                Stopped,
            ],
            Self::WebhookSecret => &[Refused, Unreachable, Stopped],
        }
    }

    /// The step's outcome for a stop by a signal or the end of input.
    pub fn stopped(self) -> Outcome {
        match self {
            Self::Redirect => Outcome::NoRedirect,
            _ => Outcome::Stopped,
        }
    }
}

impl fmt::Display for Step {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

/// How a step failed. Which outcomes a step has is [`Step::outcomes`]. A report's `detail`, our
/// own words for the cause, follows the reason of a `stopped` one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Outcome {
    /// The manifest holds fields GitHub's form would refuse.
    Invalid,
    /// The key store cannot be opened, migrated or written.
    Unavailable,
    /// A write after the conversion failed.
    WriteFailed,
    /// The settings cannot take the App's block.
    NotInsertable,
    /// A public App holds the name.
    Taken,
    /// The page cannot be served.
    NotServed,
    /// No redirect came.
    NoRedirect,
    /// The redirect's code is not of the form GitHub issues.
    Malformed,
    /// GitHub answered the conversion with a 404: the code is spent or expired.
    Spent,
    /// GitHub refused the call with another status.
    Refused,
    /// GitHub's answer could not be read.
    Unreachable,
    /// GitHub's answer is not what was asked for.
    MalformedAnswer,
    /// GitHub gave another App than the one named.
    OtherApp,
    /// The App's permissions or events differ from the manifest's.
    Differ,
    /// GitHub's answer lists the App's permissions or events in a shape that cannot be compared.
    Uncompared,
    /// The App's bot user cannot be read.
    NotFound,
    /// The recovery has no key.
    NoKey,
    /// A signal or the end of input stopped the step.
    Stopped,
}

/// Every outcome.
pub const OUTCOMES: [Outcome; 18] = [
    Outcome::Invalid,
    Outcome::Unavailable,
    Outcome::WriteFailed,
    Outcome::NotInsertable,
    Outcome::Taken,
    Outcome::NotServed,
    Outcome::NoRedirect,
    Outcome::Malformed,
    Outcome::Spent,
    Outcome::Refused,
    Outcome::Unreachable,
    Outcome::MalformedAnswer,
    Outcome::OtherApp,
    Outcome::Differ,
    Outcome::Uncompared,
    Outcome::NotFound,
    Outcome::NoKey,
    Outcome::Stopped,
];

impl Outcome {
    /// The outcome's id, as reports and `setup app-report` spell it.
    pub fn id(self) -> &'static str {
        match self {
            Self::Invalid => "invalid",
            Self::Unavailable => "unavailable",
            Self::WriteFailed => "write-failed",
            Self::NotInsertable => "not-insertable",
            Self::Taken => "taken",
            Self::NotServed => "not-served",
            Self::NoRedirect => "no-redirect",
            Self::Malformed => "malformed",
            Self::Spent => "spent",
            Self::Refused => "refused",
            Self::Unreachable => "unreachable",
            Self::MalformedAnswer => "malformed-answer",
            Self::OtherApp => "other-app",
            Self::Differ => "differ",
            Self::Uncompared => "uncompared",
            Self::NotFound => "not-found",
            Self::NoKey => "no-key",
            Self::Stopped => "stopped",
        }
    }
}

/// What a step reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum State {
    /// The step is done.
    Done,
    /// The step waits, on the person or on GitHub.
    Waiting,
    /// The step failed, with its outcome.
    Failed(Outcome),
}

impl State {
    /// The state's id: `done`, `waiting`, or the failure's outcome id.
    pub fn id(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Waiting => "waiting",
            Self::Failed(outcome) => outcome.id(),
        }
    }

    /// The state whose id is `id`: `done`, `waiting`, or an outcome id for a failure.
    pub fn parse(id: &str) -> Option<Self> {
        match id {
            "done" => Some(Self::Done),
            "waiting" => Some(Self::Waiting),
            _ => OUTCOMES
                .into_iter()
                .find(|outcome| outcome.id() == id)
                .map(Self::Failed),
        }
    }

    /// Every state `step` can report: done, waiting and each of its failures.
    pub fn all(step: Step) -> Vec<Self> {
        let mut states = vec![Self::Done, Self::Waiting];
        states.extend(step.outcomes().iter().copied().map(Self::Failed));
        states
    }
}

/// The non-secret facts a report is written from. Only `name` is needed by every report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Facts {
    /// The App's name, which GitHub makes its slug.
    pub name: String,
    /// The organisation that owns the App, or `None` for the person's own account.
    pub owner: Option<String>,
    /// GitHub's web address, [`DEFAULT_WEB`] by default.
    pub web: String,
    /// The App's id, once the conversion or `GET /app` gave it.
    pub id: Option<u64>,
    /// GitHub's HTTP status, for a refusal.
    pub status: Option<u16>,
    /// The items the report lists: fields GitHub would refuse or created differently, what is
    /// stored, or the App GitHub gave instead.
    pub fields: Vec<String>,
    /// The page file, which a browser on another machine opens.
    pub page_file: Option<String>,
    /// The page's address on this host.
    pub page_url: Option<String>,
    /// The command that runs the step again.
    pub rerun: Option<String>,
    /// The command that recovers the App; without it, recovery is deleting and creating it again.
    pub recover: Option<String>,
    /// The command that deletes what a failed run put in the key store.
    pub cleanup: Option<String>,
    /// Our own words for why a local step failed, such as a store's error chain.
    pub detail: Option<String>,
    /// The App is kept without a key or secrets, as the dogfood envoy's is: only its key-less
    /// config is stored.
    pub keyless: bool,
}

impl Facts {
    /// The facts of the App `name`, on GitHub's default web address, with nothing else known.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            owner: None,
            web: DEFAULT_WEB.to_owned(),
            id: None,
            status: None,
            fields: Vec::new(),
            page_file: None,
            page_url: None,
            rerun: None,
            recover: None,
            cleanup: None,
            detail: None,
            keyless: false,
        }
    }

    /// The App's settings page.
    fn settings_url(&self) -> String {
        format!("{}/{}", self.apps_url(), self.name)
    }

    /// The owner's list of Apps.
    fn apps_url(&self) -> String {
        let web = self.web.trim_end_matches('/');
        match &self.owner {
            Some(owner) => format!("{web}/organizations/{owner}/settings/apps"),
            None => format!("{web}/settings/apps"),
        }
    }

    /// The App, with its id when known.
    fn app(&self) -> String {
        match self.id {
            Some(id) => format!("{} (id {id})", self.name),
            None => self.name.clone(),
        }
    }

    /// The detail, as a parenthesised suffix.
    fn detail(&self) -> String {
        self.detail
            .as_ref()
            .map_or_else(String::new, |detail| format!(" ({detail})"))
    }

    /// The listed items, comma-separated.
    fn listed(&self) -> String {
        self.fields.join(", ")
    }

    /// How to delete the App, and what a failed run put in the key store.
    fn delete(&self) -> String {
        match &self.cleanup {
            Some(cleanup) => format!(
                "delete it at {} and its key with `{cleanup}`, then run again",
                self.settings_url()
            ),
            None => format!("delete it at {} and run again", self.settings_url()),
        }
    }

    /// The next action once the App exists without stored credentials or settings.
    fn recover_or_delete(&self) -> String {
        match &self.recover {
            Some(recover) => format!("recover it with `{recover}`, or {}", self.delete()),
            None => self.delete(),
        }
    }

    /// The command that runs the recovery again.
    fn rerun_recovery(&self) -> String {
        match &self.rerun {
            Some(rerun) => format!("`{rerun}`"),
            None => "the recovery".to_owned(),
        }
    }
}

/// Why a report cannot be made from what it was given.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ReportError {
    /// The step has no such failure.
    #[error("the step {step} has no state {state}")]
    ForeignState {
        /// The step.
        step: Step,
        /// The state's id.
        state: &'static str,
    },
    /// A fact the outcome needs is missing.
    #[error("the report {step} {state} needs {fact}")]
    MissingFact {
        /// The step.
        step: Step,
        /// The state's id.
        state: &'static str,
        /// The fact's option name.
        fact: &'static str,
    },
    /// A fact holds a line break or another control character.
    #[error("the fact {fact} holds a control character")]
    ControlCharacter {
        /// The fact's option name.
        fact: &'static str,
    },
}

/// One step's report: its step, its state and the facts its text is written from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    step: Step,
    state: State,
    facts: Facts,
}

impl Report {
    /// The report of `step` in `state` from `facts`.
    ///
    /// # Errors
    ///
    /// [`ReportError::ForeignState`] for a failure the step does not have,
    /// [`ReportError::MissingFact`] for an empty name or a fact the outcome needs, and
    /// [`ReportError::ControlCharacter`] for a fact with a line break in it.
    pub fn new(step: Step, state: State, facts: Facts) -> Result<Self, ReportError> {
        let id = state.id();
        if let State::Failed(outcome) = state
            && !step.outcomes().contains(&outcome)
        {
            return Err(ReportError::ForeignState { step, state: id });
        }
        let missing = |fact| ReportError::MissingFact {
            step,
            state: id,
            fact,
        };
        if facts.name.is_empty() {
            return Err(missing("--name"));
        }
        let texts = [
            ("--name", Some(&facts.name)),
            ("--owner", facts.owner.as_ref()),
            ("--web", Some(&facts.web)),
            ("--page-file", facts.page_file.as_ref()),
            ("--page-url", facts.page_url.as_ref()),
            ("--rerun", facts.rerun.as_ref()),
            ("--recover", facts.recover.as_ref()),
            ("--cleanup", facts.cleanup.as_ref()),
            ("--detail", facts.detail.as_ref()),
        ];
        let fields = facts.fields.iter().map(|field| ("--field", Some(field)));
        for (fact, text) in texts.into_iter().chain(fields) {
            if text.is_some_and(|text| text.chars().any(char::is_control)) {
                return Err(ReportError::ControlCharacter { fact });
            }
        }
        let needs = match (step, state) {
            (Step::Manifest, State::Failed(Outcome::Invalid))
            | (Step::Permissions, State::Failed(Outcome::Differ))
            | (Step::Conversion | Step::AppKey, State::Failed(Outcome::OtherApp)) => {
                facts.fields.is_empty().then_some("--field")
            }
            (
                Step::Conversion | Step::AppKey | Step::WebhookSecret,
                State::Failed(Outcome::Refused),
            ) => facts.status.is_none().then_some("--status"),
            (Step::BotUser, State::Failed(Outcome::NotFound)) => {
                facts.rerun.is_none().then_some("--rerun")
            }
            _ => None,
        };
        if let Some(fact) = needs {
            return Err(missing(fact));
        }
        Ok(Self { step, state, facts })
    }

    /// The report's step.
    pub fn step(&self) -> Step {
        self.step
    }

    /// The report's state.
    pub fn state(&self) -> State {
        self.state
    }

    /// Whether the report is a failure.
    pub fn failed(&self) -> bool {
        matches!(self.state, State::Failed(_))
    }

    /// The report's lines, as the module doc sets out, with no line ending.
    pub fn lines(&self) -> Vec<String> {
        let step = self.step.id();
        match self.state {
            State::Done => vec![format!("{step}: done: {}", self.done())],
            State::Waiting => {
                let (line, next) = self.waiting();
                let mut lines = vec![format!("{step}: waiting: {line}")];
                lines.extend(next.map(|next| format!("next: {next}")));
                lines
            }
            State::Failed(outcome) => {
                let mut failure = self.failure(outcome);
                if outcome == Outcome::Stopped {
                    failure.reason.push_str(&self.facts.detail());
                }
                vec![
                    format!("{step}: failed: {}", failure.reason),
                    format!("on GitHub: {}", failure.github),
                    format!("here: {}", failure.here),
                    format!("next: {}", failure.next),
                ]
            }
        }
    }

    /// The done line's text.
    fn done(&self) -> String {
        let f = &self.facts;
        let app = f.app();
        match self.step {
            Step::Manifest => {
                format!("the manifest of {app} passes the checks GitHub's form makes")
            }
            Step::KeyStore if f.id.is_some() => format!("{app}'s credentials are stored"),
            Step::KeyStore => format!("the key store can be written{}", f.detail()),
            Step::Settings if f.id.is_some() => format!("{app} is written to the settings"),
            Step::Settings => format!("the settings can take {app}'s block"),
            Step::Name => format!("GitHub gave {app} its name"),
            Step::Page => match (&f.page_url, &f.page_file) {
                (Some(url), Some(file)) => {
                    format!("the page is served at {url} and written to {file}")
                }
                (Some(url), None) => format!("the page is served at {url}"),
                (None, Some(file)) => format!("the page is written to {file}"),
                (None, None) => "the page is ready".to_owned(),
            },
            Step::Form => format!("GitHub's form for {app} was confirmed"),
            Step::Redirect => format!("GitHub's redirect brought {app}'s code"),
            Step::Code => "the code is of the form GitHub issues".to_owned(),
            Step::Conversion => format!("GitHub created {app} and gave its credentials once"),
            Step::Permissions => format!("{app} has the manifest's permissions and events"),
            Step::BotUser => format!("{app}'s bot user is recorded"),
            Step::AppKey => format!("the key is one of {app}'s keys"),
            Step::WebhookSecret => format!("{app}'s webhook secret is set"),
        }
    }

    /// The waiting line's text, and its instruction when the tool must give one.
    fn waiting(&self) -> (String, Option<String>) {
        let f = &self.facts;
        let app = f.app();
        match self.step {
            Step::Manifest => (format!("checking the manifest of {app}"), None),
            Step::KeyStore if f.id.is_some() => (
                format!("the key store write failed{}; {app}'s credentials are kept in memory", f.detail()),
                Some("press Enter to try again".to_owned()),
            ),
            Step::KeyStore => ("checking the key store".to_owned(), None),
            Step::Settings if f.id.is_some() => (
                format!("the settings write failed{}; {app}'s block is kept in memory", f.detail()),
                Some("press Enter to try again".to_owned()),
            ),
            Step::Settings => (format!("checking that the settings can take {app}'s block"), None),
            Step::Name => match f.status {
                Some(404) => (
                    format!(
                        "no public App holds the name {}; GitHub's form shows whether a private \
                         App, or a renamed App's held slug, holds it",
                        f.name
                    ),
                    None,
                ),
                Some(status) => (
                    format!(
                        "whether the name {} is free was not checked (GitHub answered {status}); \
                         GitHub's form shows whether it is taken",
                        f.name
                    ),
                    None,
                ),
                None => (
                    format!(
                        "whether the name {} is free was not checked; GitHub's form shows \
                         whether it is taken",
                        f.name
                    ),
                    None,
                ),
            },
            Step::Page => ("serving the page".to_owned(), None),
            Step::Form => {
                let open = match (&f.page_url, &f.page_file) {
                    (Some(url), Some(file)) => match loopback_port(url) {
                        Some(port) => format!(
                            "open {url} in a browser on this host, or {file} on another machine \
                             with `ssh -L {port}:127.0.0.1:{port} <this host>` for GitHub's \
                             redirect"
                        ),
                        None => format!(
                            "open {url} in a browser on this host, or {file} on another machine"
                        ),
                    },
                    (Some(url), None) => format!("open {url} in a browser"),
                    (None, Some(file)) => format!("open {file} in a browser"),
                    (None, None) => {
                        "once the listener says it is listening, open the page it names in a \
                         browser"
                            .to_owned()
                    }
                };
                (
                    format!(
                        "GitHub's form creates {app} and shows any refusal of the manifest or \
                         of the name"
                    ),
                    Some(format!("{open}, signed in to GitHub as an owner of {}, and confirm the form", f.owner.as_deref().unwrap_or("the account"))),
                )
            }
            Step::Redirect => (
                format!("waiting for GitHub's redirect with {app}'s code"),
                Some(
                    "when the redirect cannot load, paste its address, or the code it carries, here"
                        .to_owned(),
                ),
            ),
            Step::Code => ("checking the code".to_owned(), None),
            Step::Conversion => (
                "converting the code once; it is never sent again".to_owned(),
                None,
            ),
            Step::Permissions => (
                format!("comparing {app}'s permissions and events with the manifest's"),
                None,
            ),
            Step::BotUser => (format!("reading {app}'s bot user"), None),
            Step::AppKey => (format!("checking the key against {app} with GET /app"), None),
            Step::WebhookSecret => (
                format!("setting {app}'s webhook secret with PATCH /app/hook/config"),
                None,
            ),
        }
    }

    /// The four parts of a failure with `outcome`.
    #[allow(
        clippy::too_many_lines,
        reason = "one arm per step and outcome, the whole catalogue in one place"
    )]
    fn failure(&self, outcome: Outcome) -> Failure {
        let f = &self.facts;
        let app = f.app();
        let nothing_created = "nothing was created";
        let nothing_stored = "nothing was stored";
        let unseen = format!(
            "{} exists only if GitHub's form was confirmed; a private App cannot be seen without \
             credentials, so look for it at {}",
            f.name,
            f.apps_url()
        );
        let exists = format!("{app} exists, and GitHub cannot give its secrets again");
        let unchanged = format!("{app} exists, unchanged");
        let new_key = format!(
            "generate and download a new private key at {}, and run {} with --key",
            f.settings_url(),
            f.rerun_recovery()
        );
        let after_missed = format!(
            "if {} is listed at {}, {}; if GitHub's form said the name is taken though none of \
             your Apps has it, a renamed App holds its old slug, so run again with another base \
             name",
            f.name,
            f.apps_url(),
            f.recover_or_delete()
        );
        // What a stored App holds here, after its writes.
        let app_stored = if f.keyless {
            "only its key-less config is stored; its key and secrets were discarded"
        } else {
            "its credentials are stored"
        };
        let stored_here = |stored: &str| {
            let mut parts = Vec::new();
            if !f.fields.is_empty() {
                parts.push(format!("stored: {}", f.listed()));
            }
            if let Some(cleanup) = &f.cleanup {
                parts.push(format!(
                    "the key is in the key store, and `{cleanup}` deletes it"
                ));
            }
            parts.push(stored.to_owned());
            parts.join("; ")
        };
        let key_put = match &f.cleanup {
            Some(cleanup) => format!(
                "the key may be in the key store, and `{cleanup}` deletes it; nothing else was \
                 stored"
            ),
            None => nothing_stored.to_owned(),
        };
        let before_page = |reason: String, next: &str| Failure {
            reason,
            github: nothing_created.to_owned(),
            here: nothing_stored.to_owned(),
            next: next.to_owned(),
        };
        match (self.step, outcome) {
            (Step::Manifest, Outcome::Invalid) => before_page(
                format!(
                    "GitHub's form would refuse these fields of {}'s manifest: {}",
                    f.name,
                    f.listed()
                ),
                "fix those fields, for example with a shorter base name, and run again",
            ),
            (Step::KeyStore, Outcome::Unavailable) => before_page(
                format!(
                    "the key store cannot be opened, migrated or written{}",
                    f.detail()
                ),
                "make the key store available and run again",
            ),
            (Step::KeyStore, Outcome::WriteFailed) => Failure {
                reason: format!("{app}'s credentials could not be stored{}", f.detail()),
                github: exists,
                here: key_put,
                next: f.recover_or_delete(),
            },
            (Step::KeyStore, Outcome::Stopped) if f.id.is_some() => Failure {
                reason: format!("stopped before {app}'s credentials were stored"),
                github: exists,
                here: key_put,
                next: f.recover_or_delete(),
            },
            (Step::Settings, Outcome::NotInsertable) => before_page(
                format!("the settings cannot take {}'s block{}", f.name, f.detail()),
                "fix the settings file and run again",
            ),
            (Step::Settings, Outcome::WriteFailed) => Failure {
                reason: format!("{app}'s settings could not be written{}", f.detail()),
                github: format!("{app} exists"),
                here: stored_here("nothing is written to the settings"),
                next: match &f.recover {
                    Some(recover) => format!("finish it with `{recover}`"),
                    None => f.delete(),
                },
            },
            (Step::Settings, Outcome::Stopped) if f.id.is_some() => Failure {
                reason: format!("stopped before {app}'s settings were written"),
                github: format!("{app} exists"),
                here: stored_here("nothing is written to the settings"),
                next: match &f.recover {
                    Some(recover) => format!("finish it with `{recover}`"),
                    None => f.delete(),
                },
            },
            (Step::Name, Outcome::Taken) => before_page(
                format!(
                    "a public App holds the name {} (GET /apps/{} answered 200)",
                    f.name, f.name
                ),
                "choose another App name (the base name, or the manifest's name) and run again",
            ),
            (Step::Page, Outcome::NotServed) => before_page(
                format!("the page cannot be served{}", f.detail()),
                "free the page's address, or make the page file's directory writable, and run \
                 again",
            ),
            (Step::Manifest | Step::KeyStore | Step::Settings | Step::Name | Step::Page, _) => {
                before_page(
                    "stopped before GitHub's form was shown".to_owned(),
                    "run again",
                )
            }
            (Step::Form, _) => Failure {
                reason: "stopped while GitHub's form was open".to_owned(),
                github: unseen,
                here: nothing_stored.to_owned(),
                next: after_missed,
            },
            (Step::Redirect, _) => Failure {
                reason: format!("no redirect came from GitHub{}", f.detail()),
                github: unseen,
                here: nothing_stored.to_owned(),
                next: after_missed,
            },
            (Step::Code, Outcome::Malformed) => Failure {
                reason: "the redirect's code is not of the form GitHub issues, so it was not sent \
                         and is not spent"
                    .to_owned(),
                github: format!("the redirect shows GitHub created {}", f.name),
                here: nothing_stored.to_owned(),
                // A tool that still serves the page keeps waiting for a valid code.
                next: match &f.page_url {
                    Some(_) => "paste the address of GitHub's redirect again, exactly as the \
                                browser shows it; the command keeps waiting for a valid code"
                        .to_owned(),
                    None => f.recover_or_delete(),
                },
            },
            (Step::Code, _) => Failure {
                reason: "stopped before the code was sent, so it is not spent".to_owned(),
                github: format!("the redirect shows GitHub created {}", f.name),
                here: nothing_stored.to_owned(),
                next: f.recover_or_delete(),
            },
            (Step::Conversion, Outcome::OtherApp) => Failure {
                reason: format!(
                    "GitHub created an App other than {}: {}",
                    f.name,
                    f.listed()
                ),
                github: format!("that App exists, and {} was not created", f.name),
                here: nothing_stored.to_owned(),
                next: format!("delete that App at {} and run again", f.apps_url()),
            },
            (Step::Conversion, outcome) => Failure {
                reason: match outcome {
                    Outcome::Spent => "GitHub answered 404: codes work once and expire an hour \
                                       after GitHub issues them"
                        .to_owned(),
                    Outcome::Refused => format!(
                        "GitHub refused the conversion with status {}",
                        f.status.unwrap_or_default()
                    ),
                    Outcome::Unreachable => "GitHub's answer to the conversion could not be read, \
                                             so whether the code was spent is unknown; it is \
                                             never sent again"
                        .to_owned(),
                    Outcome::MalformedAnswer => {
                        "GitHub's answer to the conversion is not a created App".to_owned()
                    }
                    _ => "stopped while the code was converted, so whether it was spent is \
                          unknown; it is never sent again"
                        .to_owned(),
                },
                github: exists,
                here: nothing_stored.to_owned(),
                next: f.recover_or_delete(),
            },
            (Step::Permissions, Outcome::Differ) => Failure {
                reason: format!(
                    "GitHub created {app} with permissions or events that differ from the \
                     manifest: {}",
                    f.listed()
                ),
                github: format!("{app} exists, at {}", f.settings_url()),
                here: app_stored.to_owned(),
                next: format!(
                    "correct them on {app}'s settings page, {}",
                    f.settings_url()
                ),
            },
            (Step::Permissions, Outcome::Uncompared) => Failure {
                reason: format!(
                    "GitHub's answer lists {app}'s permissions or events in a shape that cannot \
                     be compared with the manifest"
                ),
                github: format!("{app} exists, at {}", f.settings_url()),
                here: app_stored.to_owned(),
                next: format!(
                    "compare them on {app}'s settings page, {}",
                    f.settings_url()
                ),
            },
            (Step::Permissions, _) => Failure {
                reason: format!("stopped while comparing {app}'s permissions and events"),
                github: format!("{app} exists, at {}", f.settings_url()),
                here: app_stored.to_owned(),
                next: format!(
                    "compare them on {app}'s settings page, {}",
                    f.settings_url()
                ),
            },
            (Step::BotUser, outcome) => Failure {
                reason: if outcome == Outcome::NotFound {
                    format!("{app}'s bot user cannot be read from GitHub{}", f.detail())
                } else {
                    format!("stopped while reading {app}'s bot user")
                },
                github: format!("{app} exists"),
                here: "its key and config are stored, without bot_user_id".to_owned(),
                next: match &f.rerun {
                    Some(rerun) => format!("run `{rerun}`"),
                    None => "record the bot user id later".to_owned(),
                },
            },
            (Step::AppKey, Outcome::Refused) => Failure {
                reason: format!(
                    "GitHub refused GET /app under the key with status {}: the key is not one of \
                     {}'s keys, or the client id is not its",
                    f.status.unwrap_or_default(),
                    f.name
                ),
                github: unchanged,
                here: nothing_stored.to_owned(),
                next: new_key,
            },
            (Step::AppKey, Outcome::OtherApp) => Failure {
                reason: format!(
                    "the key and the client id are another App's, not {}'s: {}",
                    f.name,
                    f.listed()
                ),
                github: unchanged,
                here: nothing_stored.to_owned(),
                next: new_key,
            },
            (Step::AppKey, Outcome::Unreachable | Outcome::MalformedAnswer) => Failure {
                reason: format!(
                    "GitHub's answer to GET /app {}",
                    if outcome == Outcome::Unreachable {
                        "could not be read"
                    } else {
                        "is not an App"
                    }
                ),
                github: unchanged,
                here: nothing_stored.to_owned(),
                next: format!("run {} again", f.rerun_recovery()),
            },
            (Step::AppKey, Outcome::NoKey) => Failure {
                reason: format!(
                    "there is no usable key for {}: neither a --key nor a stored key{}",
                    f.name,
                    f.detail()
                ),
                github: unchanged,
                here: nothing_stored.to_owned(),
                next: new_key,
            },
            (Step::AppKey, _) => Failure {
                reason: "the recovery stopped before anything was stored".to_owned(),
                github: unchanged,
                here: nothing_stored.to_owned(),
                next: format!("run {} again", f.rerun_recovery()),
            },
            (Step::WebhookSecret, Outcome::Refused) => Failure {
                reason: format!(
                    "GitHub refused PATCH /app/hook/config with status {}",
                    f.status.unwrap_or_default()
                ),
                github: format!("{app} exists, and its webhook secret is unchanged"),
                here: nothing_stored.to_owned(),
                next: format!("run {} again", f.rerun_recovery()),
            },
            (Step::WebhookSecret, Outcome::Unreachable) => Failure {
                reason: "GitHub's answer to PATCH /app/hook/config could not be read, so whether \
                         GitHub holds the new webhook secret is unknown"
                    .to_owned(),
                github: format!("{app} exists"),
                here: nothing_stored.to_owned(),
                next: format!("run {} again", f.rerun_recovery()),
            },
            (Step::WebhookSecret, _) => Failure {
                reason: "stopped while the webhook secret was set, so whether GitHub holds the \
                         new one is unknown"
                    .to_owned(),
                github: format!("{app} exists"),
                here: nothing_stored.to_owned(),
                next: format!("run {} again", f.rerun_recovery()),
            },
        }
    }
}

/// The four parts of a failed report.
struct Failure {
    reason: String,
    github: String,
    here: String,
    next: String,
}

/// `report`'s lines, each ended by LF: what `setup app-report` prints.
pub fn render(report: &Report) -> String {
    let mut text = String::new();
    for line in report.lines() {
        text.push_str(&line);
        text.push('\n');
    }
    text
}

/// The permissions and events GitHub created that differ from the manifest's `permissions` and
/// `events`, as report fields: `permission:NAME=ACCESS` for each permission whose access differs,
/// with `none` for one GitHub did not grant, then `event:NAME=none` for each event GitHub did not
/// subscribe and `event:NAME=subscribed` for each it added, each in name order.
pub fn differences(
    permissions: &[(&str, &str)],
    events: &[&str],
    got_permissions: &AppPermissions,
    got_events: &[String],
) -> Vec<String> {
    let mut names: Vec<&str> = permissions
        .iter()
        .map(|(name, _)| *name)
        .chain(got_permissions.keys().map(String::as_str))
        .collect();
    names.sort_unstable();
    names.dedup();
    let mut fields = Vec::new();
    for name in names {
        let wanted = permissions
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, access)| *access);
        let got = got_permissions.get(name).map(String::as_str);
        if wanted != got {
            fields.push(format!("permission:{name}={}", got.unwrap_or("none")));
        }
    }
    let mut event_names: Vec<&str> = events
        .iter()
        .copied()
        .chain(got_events.iter().map(String::as_str))
        .collect();
    event_names.sort_unstable();
    event_names.dedup();
    for name in event_names {
        let wanted = events.contains(&name);
        let got = got_events.iter().any(|event| event == name);
        match (wanted, got) {
            (true, false) => fields.push(format!("event:{name}=none")),
            (false, true) => fields.push(format!("event:{name}=subscribed")),
            _ => {}
        }
    }
    fields
}

/// The port of a loopback page address such as `http://127.0.0.1:8765/`.
fn loopback_port(url: &str) -> Option<&str> {
    let rest = url
        .strip_prefix("http://127.0.0.1:")
        .or_else(|| url.strip_prefix("http://localhost:"))?;
    let port = rest.trim_end_matches('/');
    (!port.is_empty() && port.bytes().all(|b| b.is_ascii_digit())).then_some(port)
}
