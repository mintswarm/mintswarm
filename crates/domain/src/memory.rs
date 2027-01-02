//! A memory's types: the [`Memory`] with its [`Scope`], [`Provenance`] and [`Created`] time, and
//! a [`MemoryChange`] to the memory store, an add, an edit or a remove of one path keyed by its
//! subject. The file's reader and writer, its path rules and the memory output check are
//! `mintswarm_rules::memory`.

use std::fmt;

use crate::digest::sha256_hex;
use crate::time::{format_utc_seconds, parse_utc_seconds};

/// The last time a [`Created`] can hold: `9999-12-31T23:59:59Z`, the last one with a four-digit
/// year, which RFC 3339 requires.
pub const CREATED_MAX: u64 = 253_402_300_799;

/// One memory: its front matter and its body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Memory {
    /// The memory's title.
    pub title: String,
    /// When the memory applies, on one line; absent in a file that has no `applies_when`, which
    /// the memory output check refuses.
    pub applies_when: Option<String>,
    /// What the memory applies to, which fixes its path.
    pub scope: Scope,
    /// The repository paths the memory is about; left out of the file when empty.
    pub paths: Vec<String>,
    /// What the memory rests on; left out of the file when absent.
    pub evidence: Option<String>,
    /// Where the memory comes from.
    pub provenance: Provenance,
    /// When the memory was created.
    pub created: Created,
    /// The body, after the front matter, verbatim.
    pub body: String,
}

/// What a memory applies to: the whole project, one pipeline step or one component.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scope {
    /// The whole project: `scope: "project"`.
    Project,
    /// One pipeline step, by its name: `scope:` with `stage: "<step>"`.
    Stage(String),
    /// One component, by its name: `scope:` with `component: "<name>"`.
    Component(String),
}

/// Where a memory comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Provenance {
    /// The dogfood session: `provenance: "session"`.
    Session,
    /// A job's step at a pin: `provenance:` with `job`, `step` and `pin`.
    Job {
        /// The job's id.
        job: String,
        /// The step's name.
        step: String,
        /// The pin the step ran at.
        pin: String,
    },
    /// A person: `provenance:` with `person: "<github login>"`. The login is any string.
    Person {
        /// The person's GitHub login.
        login: String,
    },
}

/// When a memory was created, in whole seconds after the Unix epoch, shown as an RFC 3339 UTC
/// time such as `2026-12-07T10:00:00Z`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Created(u64);

impl Created {
    /// The time `secs` seconds after the Unix epoch; `None` past `9999-12-31T23:59:59Z`, which
    /// has no four-digit year.
    pub fn from_unix_seconds(secs: u64) -> Option<Self> {
        (secs <= CREATED_MAX).then_some(Created(secs))
    }

    /// The seconds after the Unix epoch.
    pub fn unix_seconds(self) -> u64 {
        self.0
    }

    /// The time `text` names, which must be `YYYY-MM-DDTHH:MM:SSZ`: an offset, a fraction or any
    /// other form is `None`.
    pub fn parse(text: &str) -> Option<Self> {
        parse_utc_seconds(text).map(Created)
    }
}

impl fmt::Display for Created {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&format_utc_seconds(self.0))
    }
}

/// What a [`MemoryChange`] does to its path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ChangeKind {
    /// A new file at a path the memory store does not hold.
    Add,
    /// A new text for a path the memory store holds.
    Edit,
    /// The removal of a path the memory store holds.
    Remove,
}

impl ChangeKind {
    /// The kind as text: `add`, `edit` or `remove`.
    pub fn as_str(self) -> &'static str {
        match self {
            ChangeKind::Add => "add",
            ChangeKind::Edit => "edit",
            ChangeKind::Remove => "remove",
        }
    }
}

impl fmt::Display for ChangeKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One change proposed to the memory store, touching one path, keyed by its kind, its path and
/// its subject.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct MemoryChange {
    /// What the change does.
    pub kind: ChangeKind,
    /// The path in the memory store the change touches.
    pub path: String,
    /// The sha256, in lowercase hex, of the new text for an add or an edit, and of the removed
    /// file's text at the base for a remove.
    pub subject: String,
}

impl MemoryChange {
    /// The change of `kind` at `path`, whose subject is the sha256 of `text`: the new text for an
    /// add or an edit, and the removed file's text at the base for a remove.
    pub fn new(kind: ChangeKind, path: impl Into<String>, text: &str) -> Self {
        MemoryChange {
            kind,
            path: path.into(),
            subject: sha256_hex(text.as_bytes()),
        }
    }
}
