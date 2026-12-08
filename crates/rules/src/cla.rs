//! The CLA check: who must sign a pull request, which CLA version each needs, and who has signed,
//! from a PR snapshot, the `contributions.cla` configuration, the recorded signatures and the
//! commits first seen, by design §9.2 to §9.4.
//!
//! [`check`] is pure and is built from staged steps, each in its own module:
//!
//! - [`attribution`]: the identity each commit counts for;
//! - [`trailers`]: the co-author trailers of each commit and what they resolve to;
//! - [`sign_off`]: the sign-off lines a text shows and whether its owner added them;
//! - [`required`] and [`covers`]: the version an identity needs and whether a signed one covers
//!   it.
//!
//! Its result is the `cla_status` data directly, with the signatures and commits the plane is
//! to record.

pub mod attribution;
pub mod sign_off;
pub mod trailers;

use std::collections::HashSet;
use std::num::NonZeroU64;

use mintswarm_config::{Cla, ClaVersion};
use mintswarm_domain::cla::{
    ClaCommitSeen, ClaCommitsSeen, ClaNewSignature, ClaNewSignatures, EditHistory, PrSnapshot,
};
use mintswarm_domain::data_kinds::{
    ClaRole, ClaSignature, ClaSignatureRecord, ClaSignatureSource, ClaSigner, ClaSignerState,
    ClaStatusData,
};
use mintswarm_domain::tracker::{Login, is_bot};

use attribution::{Attribution, Who, attribute, is_exempt_login};
use trailers::{Resolution, author_emails, co_authors, identity, resolve};

/// The most commits the code host lists for a pull request.
pub const COMMIT_CAP: u64 = 250;

/// The identity of the entry a pull request with more commits than [`COMMIT_CAP`] gets.
pub const CAP_IDENTITY: &str = "more than 250 commits";

/// The identity of the entry a commit list that does not reach the head gets.
pub const HEAD_IDENTITY: &str = "commits not read to the head";

/// What a CLA check gives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaOutcome {
    /// The pull request's CLA status.
    pub status: ClaStatusData,
    /// The signatures found that no recorded one covered, to record.
    pub signatures: ClaNewSignatures,
    /// The commits seen for the first time, at the check's time, to record.
    pub commits: ClaCommitsSeen,
}

/// The version an identity whose latest submission is at `time` needs: the newest version
/// published at or before `time`, or the oldest when none was. Times are
/// `YYYY-MM-DDTHH:MM:SSZ` text, compared as text.
pub fn required<'c>(cla: &'c Cla, time: &str) -> &'c ClaVersion {
    let versions = cla.versions();
    versions
        .iter()
        .rev()
        .find(|version| version.published_at() <= time)
        .or_else(|| versions.first())
        .unwrap_or_else(|| cla.newest())
}

/// Whether a signature of version `signed` covers the `required` version: `signed` is configured
/// and is `required` or a later one.
pub fn covers(cla: &Cla, signed: &str, required: &str) -> bool {
    match (position(cla, signed), position(cla, required)) {
        (Some(signed), Some(required)) => signed >= required,
        _ => false,
    }
}

fn position(cla: &Cla, version: &str) -> Option<usize> {
    cla.versions()
        .iter()
        .position(|configured| configured.version() == version)
}

/// Check `snapshot` against `cla`, the recorded `signatures` and the commits `seen` before; a
/// commit not seen before is first seen at `now`.
pub fn check(
    snapshot: &PrSnapshot,
    cla: &Cla,
    signatures: &[ClaSignatureRecord],
    seen: &[ClaCommitSeen],
    now: &str,
) -> ClaOutcome {
    let mut commits = ClaCommitsSeen::default();
    let mut listed: HashSet<&str> = HashSet::new();
    let times: Vec<&str> = snapshot
        .commits
        .iter()
        .map(
            |commit| match seen.iter().find(|row| row.sha == commit.sha) {
                Some(row) => row.first_seen_at.as_str(),
                None => {
                    if listed.insert(&commit.sha) {
                        commits.commits.push(ClaCommitSeen {
                            sha: commit.sha.clone(),
                            first_seen_at: now.to_owned(),
                        });
                    }
                    now
                }
            },
        )
        .collect();

    let author = &snapshot.pull_request.author;
    let pr_author = Who {
        login: author.login.clone(),
        id: Some(author.id),
    };
    let mut entries = Entries::default();
    let author_exempt = if is_bot(&author.login.0, Some(&author.r#type)) {
        Some(REASON_BOT)
    } else if is_exempt_login(&author.login, cla) {
        Some(REASON_EXEMPT_LOGIN)
    } else {
        None
    };
    entries.account(pr_author.clone(), ClaRole::PrAuthor, author_exempt, None);

    let emails = author_emails(&snapshot.commits);
    for (commit, time) in snapshot.commits.iter().zip(&times) {
        let time = Some(*time);
        match attribute(commit, cla) {
            Attribution::Author(who) | Attribution::Committer(who) => {
                entries.account(who, ClaRole::Author, None, time);
            }
            Attribution::PrAuthor => {
                entries.account(pr_author.clone(), ClaRole::Author, None, time);
            }
            Attribution::Exempt(who) => {
                entries.account(who, ClaRole::Author, Some(REASON_SELF_COMMITTED), time);
            }
            Attribution::Unresolved { name, email } => {
                entries.unresolved(
                    identity(&name, &email),
                    &email,
                    ClaRole::Author,
                    REASON_UNRESOLVED_AUTHOR,
                    time,
                );
            }
        }
        for trailer in co_authors(&commit.message) {
            match resolve(&trailer, cla, &emails) {
                Resolution::Exempt => entries.exempt_trailer(&trailer, time),
                Resolution::Account(who) => {
                    entries.account(who, ClaRole::CoAuthor, None, time);
                }
                Resolution::Unresolved => entries.unresolved(
                    trailer.identity(),
                    &trailer.email,
                    ClaRole::CoAuthor,
                    REASON_UNRESOLVED_TRAILER,
                    time,
                ),
            }
        }
    }

    let listed_count = u64::try_from(snapshot.commits.len()).unwrap_or(u64::MAX);
    let head = &snapshot.pull_request.head.sha;
    let incomplete = if snapshot.commits_truncated || snapshot.commits_total > COMMIT_CAP {
        Some(Incomplete {
            identity: CAP_IDENTITY,
            reason: format!(
                "the pull request has {} commits and only the first {COMMIT_CAP} are listed",
                snapshot.commits_total
            ),
        })
    } else if snapshot.commits_total > listed_count
        || snapshot.commits.last().is_none_or(|last| last.sha != *head)
    {
        Some(Incomplete {
            identity: HEAD_IDENTITY,
            reason: format!("the commits listed do not reach the head {head}"),
        })
    } else {
        None
    };

    let latest_any = times.iter().copied().max();
    let newest = cla.newest();
    let mut new_signatures = ClaNewSignatures::default();
    let mut signers: Vec<ClaSigner> = entries
        .0
        .into_iter()
        .map(|entry| {
            signer(
                entry,
                snapshot,
                cla,
                signatures,
                latest_any,
                &mut new_signatures,
            )
        })
        .collect();
    if let Some(incomplete) = incomplete {
        signers.push(ClaSigner {
            identity: incomplete.identity.to_owned(),
            login: None,
            user_id: None,
            roles: Vec::new(),
            state: ClaSignerState::Unresolved,
            required_version: None,
            line: None,
            reason: Some(incomplete.reason),
            signature: None,
        });
    }
    let complete = signers.iter().all(|signer| {
        matches!(
            signer.state,
            ClaSignerState::Signed | ClaSignerState::Exempt
        )
    });
    ClaOutcome {
        status: ClaStatusData {
            version: newest.version().to_owned(),
            head: head.clone(),
            complete,
            signers,
        },
        signatures: new_signatures,
        commits,
    }
}

const REASON_BOT: &str = "a bot account";
const REASON_EXEMPT_LOGIN: &str = "a login under exempt.logins";
const REASON_SELF_COMMITTED: &str = "the author of a verified commit it committed itself";
const REASON_EXEMPT_TRAILER: &str = "a co-author trailer whose e-mail is under exempt.trailers";
const REASON_UNRESOLVED_AUTHOR: &str = "a commit author that resolves to no account";
const REASON_UNRESOLVED_TRAILER: &str = "a co-author trailer that resolves to no account";

/// The entry an incomplete commit list adds.
struct Incomplete {
    identity: &'static str,
    reason: String,
}

/// How an entry is keyed for merging.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Key {
    /// An account, by its id, or its login ignoring case when an id is missing.
    Account,
    /// An identity that resolves to no account, by its lower-cased e-mail.
    Unresolved(String),
    /// An exempt co-author trailer, by its lower-cased e-mail.
    ExemptTrailer(String),
}

/// One signer, merged from the contributions that name it.
struct Entry {
    key: Key,
    identity: String,
    login: Option<Login>,
    user_id: Option<NonZeroU64>,
    roles: Vec<ClaRole>,
    /// Whether any contribution is not exempt.
    required: bool,
    /// The reason of the first contribution, for an exempt or unresolved signer.
    reason: &'static str,
    /// The latest first-seen time of the commits that count for the signer.
    latest: Option<String>,
}

impl Entry {
    fn add(&mut self, role: ClaRole, time: Option<&str>) {
        if !self.roles.contains(&role) {
            self.roles.push(role);
        }
        if let Some(time) = time
            && self.latest.as_deref().is_none_or(|latest| time > latest)
        {
            self.latest = Some(time.to_owned());
        }
    }
}

/// The signers in the order found.
#[derive(Default)]
struct Entries(Vec<Entry>);

impl Entries {
    /// Add an account's contribution; `exempt` holds its reason when it is exempt. Accounts
    /// merge by id, then by login ignoring case when either side lacks an id.
    fn account(
        &mut self,
        who: Who,
        role: ClaRole,
        exempt: Option<&'static str>,
        time: Option<&str>,
    ) {
        let by_id = who.id.and_then(|id| {
            self.0
                .iter()
                .position(|entry| entry.key == Key::Account && entry.user_id == Some(id))
        });
        let found = by_id.or_else(|| {
            self.0.iter().position(|entry| {
                entry.key == Key::Account
                    && (entry.user_id.is_none() || who.id.is_none())
                    && entry
                        .login
                        .as_ref()
                        .is_some_and(|login| login.0.eq_ignore_ascii_case(&who.login.0))
            })
        });
        match found {
            Some(index) => {
                let entry = &mut self.0[index];
                if entry.user_id.is_none() {
                    entry.user_id = who.id;
                }
                if exempt.is_none() {
                    entry.required = true;
                }
                entry.add(role, time);
            }
            None => {
                let mut entry = Entry {
                    key: Key::Account,
                    identity: who.login.0.clone(),
                    login: Some(who.login),
                    user_id: who.id,
                    roles: Vec::new(),
                    required: exempt.is_none(),
                    reason: exempt.unwrap_or(""),
                    latest: None,
                };
                entry.add(role, time);
                self.0.push(entry);
            }
        }
    }

    /// Add an identity that resolves to no account; such identities merge by e-mail.
    fn unresolved(
        &mut self,
        identity: String,
        email: &str,
        role: ClaRole,
        reason: &'static str,
        time: Option<&str>,
    ) {
        self.keyed(
            Key::Unresolved(email.to_ascii_lowercase()),
            identity,
            role,
            reason,
            time,
        );
    }

    /// Add an exempt co-author trailer; it merges only with exempt trailers of its e-mail.
    fn exempt_trailer(&mut self, trailer: &trailers::Trailer, time: Option<&str>) {
        self.keyed(
            Key::ExemptTrailer(trailer.email.to_ascii_lowercase()),
            trailer.identity(),
            ClaRole::CoAuthor,
            REASON_EXEMPT_TRAILER,
            time,
        );
    }

    fn keyed(
        &mut self,
        key: Key,
        identity: String,
        role: ClaRole,
        reason: &'static str,
        time: Option<&str>,
    ) {
        if let Some(entry) = self.0.iter_mut().find(|entry| entry.key == key) {
            entry.add(role, time);
            return;
        }
        let mut entry = Entry {
            key,
            identity,
            login: None,
            user_id: None,
            roles: Vec::new(),
            required: false,
            reason,
            latest: None,
        };
        entry.add(role, time);
        self.0.push(entry);
    }
}

/// The signer an entry gives; a signature found in the snapshot joins `new_signatures`.
fn signer(
    entry: Entry,
    snapshot: &PrSnapshot,
    cla: &Cla,
    signatures: &[ClaSignatureRecord],
    latest_any: Option<&str>,
    new_signatures: &mut ClaNewSignatures,
) -> ClaSigner {
    let mut signer = ClaSigner {
        identity: entry.identity,
        login: entry.login,
        user_id: entry.user_id,
        roles: entry.roles,
        state: ClaSignerState::Pending,
        required_version: None,
        line: None,
        reason: None,
        signature: None,
    };
    match entry.key {
        Key::Unresolved(_) => {
            signer.state = ClaSignerState::Unresolved;
            signer.reason = Some(entry.reason.to_owned());
            return signer;
        }
        Key::ExemptTrailer(_) => {
            signer.state = ClaSignerState::Exempt;
            signer.reason = Some(entry.reason.to_owned());
            return signer;
        }
        Key::Account if !entry.required => {
            signer.state = ClaSignerState::Exempt;
            signer.reason = Some(entry.reason.to_owned());
            return signer;
        }
        Key::Account => {}
    }
    let version = match entry.latest.as_deref().or(latest_any) {
        Some(time) => required(cla, time),
        None => cla.newest(),
    };
    if version.version() != cla.newest().version() {
        signer.required_version = Some(version.version().to_owned());
    }
    signer.line = Some(version.line().to_owned());
    if let Some(row) = recorded(&signer, cla, signatures, version.version()) {
        signer.state = ClaSignerState::Signed;
        signer.signature = Some(ClaSignature {
            version: row.version.clone(),
            source: row.source,
            url: row.url.clone(),
            sha256: row.sha256.clone(),
            edited_at: row.edited_at.clone(),
        });
        return signer;
    }
    if let Some(found) = found_signature(&signer, snapshot, cla, version.version()) {
        signer.state = ClaSignerState::Signed;
        signer.signature = Some(ClaSignature {
            version: found.version.clone(),
            source: found.source,
            url: found.url.clone(),
            sha256: found.sha256.clone(),
            edited_at: found.edited_at.clone(),
        });
        new_signatures.signatures.push(found);
    }
    signer
}

/// The recorded signature of the newest configured version that covers `required` for
/// `signer`, matched by user id, or by login ignoring case when no id is known.
fn recorded<'r>(
    signer: &ClaSigner,
    cla: &Cla,
    signatures: &'r [ClaSignatureRecord],
    required: &str,
) -> Option<&'r ClaSignatureRecord> {
    signatures
        .iter()
        .filter(|row| match (signer.user_id, &signer.login) {
            (Some(id), _) => row.user_id == id,
            (None, Some(login)) => row.login.0.eq_ignore_ascii_case(&login.0),
            (None, None) => false,
        })
        .filter(|row| covers(cla, &row.version, required))
        .max_by_key(|row| position(cla, &row.version))
}

/// A text that may hold a signature.
struct Source<'s> {
    created_at: &'s str,
    text: &'s str,
    history: &'s EditHistory,
    owner: &'s Login,
    owner_id: NonZeroU64,
    kind: ClaSignatureSource,
    comment_id: Option<NonZeroU64>,
    url: &'s str,
    sha256: &'s str,
}

/// The signature `signer` gave in the snapshot that covers `required`: from the first source by
/// creation time, the PR description for the PR author and each comment the signer posted, that
/// shows a covering sign-off line its owner added, the newest such version.
fn found_signature(
    signer: &ClaSigner,
    snapshot: &PrSnapshot,
    cla: &Cla,
    required: &str,
) -> Option<ClaNewSignature> {
    let login = signer.login.as_ref()?;
    let pull_request = &snapshot.pull_request;
    let mut sources: Vec<Source<'_>> = Vec::new();
    if signer.roles.contains(&ClaRole::PrAuthor) {
        sources.push(Source {
            created_at: &snapshot.body_history.created_at,
            text: &pull_request.body,
            history: &snapshot.body_history,
            owner: &pull_request.author.login,
            owner_id: pull_request.author.id,
            kind: ClaSignatureSource::PrBody,
            comment_id: None,
            url: &pull_request.url,
            sha256: &pull_request.body_sha256,
        });
    }
    for comment in &snapshot.comments {
        let Some(author) = &comment.author else {
            continue;
        };
        let theirs = match signer.user_id {
            Some(id) => author.id == id,
            None => author.login.0.eq_ignore_ascii_case(&login.0),
        };
        if theirs {
            sources.push(Source {
                created_at: &comment.created_at,
                text: &comment.body,
                history: &comment.history,
                owner: &author.login,
                owner_id: author.id,
                kind: ClaSignatureSource::Comment,
                comment_id: Some(comment.id),
                url: &comment.url,
                sha256: &comment.sha256,
            });
        }
    }
    sources.sort_by(|a, b| a.created_at.cmp(b.created_at));
    sources.iter().find_map(|source| {
        sign_off::signed_versions(source.text, cla)
            .into_iter()
            .rev()
            .filter(|version| covers(cla, version.version(), required))
            .find_map(|version| {
                let editor = sign_off::added_by_owner(
                    source.text,
                    source.history,
                    source.owner,
                    cla,
                    version.version(),
                )?;
                Some(ClaNewSignature {
                    user_id: source.owner_id,
                    login: source.owner.clone(),
                    version: version.version().to_owned(),
                    source: source.kind,
                    comment_id: source.comment_id,
                    url: source.url.to_owned(),
                    sha256: source.sha256.to_owned(),
                    editor_login: editor,
                    edited_at: sign_off::edited_at(source.history).to_owned(),
                })
            })
    })
}
