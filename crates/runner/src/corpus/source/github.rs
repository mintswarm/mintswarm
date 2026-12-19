//! The GitHub corpus source, design #848 §5.2, §5.4 and §7.1: the project's GitHub trackers,
//! tracking and source, read with `MSW_TOKEN`, under the dogfood session only. It never mints a
//! token.
//!
//! [`GitHubSource::changes`] makes one incremental pass over its trackers, in the order they were
//! given. Every GitHub read comes first: step 1 once, then steps 2 to 6 for each tracker in turn,
//! against that tracker's repository:
//!
//! 1. the head of the settings location's branch, then its `config.yaml` at that commit, for
//!    `tracker.ingest.trusted.authors` and `tracker.kinds`: the interim rule of a settings
//!    commit that holds `config.yaml` in place of `settings.yaml`. The one `tracker.kinds` types
//!    the items of every tracker;
//! 2. the items, issues and pull requests, then the comments, each updated since the tracker's
//!    own `since` in `meta.trackers` (everything without one), deduplicated by number and by id;
//! 3. for each listed item by number, its parent and sub-issues when `sub_issues_summary.total`
//!    is positive, and its blocked-by links when `total_blocked_by` is; nothing for any other.
//!    Every link into another repository is skipped, another synced tracker's included;
//! 4. for each item with listed comments that the item listing lacks, the item and its comments
//!    since the cursor; a 404 drops the item and its comments from the pass;
//! 5. for each item whose title differs from the stored one, all its comments, since every comment
//!    chunk carries the title;
//! 6. on a tracking tracker or a source with an installation, the permission of each author
//!    login in play whose `authors` row of that tracker is missing or older than 24 hours by the
//!    tracker's item listing `Date`, in sorted lower-case order; a 404 is no permission. A source
//!    without an installation reads no permission.
//!
//! Trust is judged per tracker, design #848 §5.2: on a tracking tracker, a login listed in
//! `trusted.authors` or one that can write on the repository; on a source with an installation,
//! one that can write on the source's repository only; on a source without one, an item or
//! comment whose `author_association` is `OWNER`, `MEMBER` or `COLLABORATOR`. Factory markers
//! count only on a tracking tracker.
//!
//! It then builds each item's documents with the domain model, with its own tracker's key and
//! role, and compares them with the corpus: an item record (fields, trust and edges) that differs
//! gives an `Item` change, and a document that is missing, deleted, or differs in its text hash or
//! its chunk hashes gives an `Upsert`, a comment's with its author's login and its `created_at`. A
//! listed comment whose live document is no longer admitted gives a `Tombstone`. A stored child
//! that a parent read in the pass no longer lists, or a child it newly lists, gets an `Item` change
//! from its stored record. The changes go by tracker in the order given, then by item number,
//! each item's `Item` change first, then its item document, then its comments by id, numbered from
//! `meta.seq + 1`. Each tracker's next cursor is its own item listing's `Date`, never the local
//! clock.
//!
//! A source made with [`GitHubSource::full_pass`] makes a full pass instead, design #848 §7.1.
//! It lists in step 2 without `since`, whatever `meta.trackers` holds, so the listings hold every
//! item and comment of each tracker. Since the listings page by offset, an entry deleted while
//! they page can push a live one out of them, so after step 3 it reads directly, with all its
//! comments, each item of the tracker with a live document that the item listing lacks, and each
//! listed item with a live comment document that the comment listing lacks, by number. An item
//! that reads back in the tracker's repository under its number is kept as read, with its step 3
//! reads; comments that read back are kept; a 404, a 410 or a reply naming another repository
//! keeps nothing. It skips steps 4 and 5, and drops every listed comment whose item is still
//! missing. Against [`StoredView::live_documents`] it then tombstones what is gone: every live
//! document of an item still missing, its item document first, and every live comment document of
//! a kept item still missing, each after that item's other changes. A stored child that is gone
//! gets no `Item` change, and a kept item's parent is only what the pass read, never a stored
//! edge. Every live document of a tracker that is not one of the source's, which is no longer
//! synced, is tombstoned too, numbered after every tracker's changes. The head records the first
//! tracker's item listing `Date`, the earliest of the pass, as `meta.full_pass_at`.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use mintswarm_config::{CONFIG_FILE, RepoConfig, load_repo_config};
use mintswarm_domain::corpus::{
    AuthorAssociation, CommentFacts, Document, DocumentKey, Evidence, FactoryLogins, ItemFacts,
    ItemState, ItemType, Part, Status, documents, is_trusted,
};
use mintswarm_domain::hosting::RepoReads;
use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::project::{Location, Tracker, TrackerRole};
use mintswarm_domain::time::parse_utc_seconds;
use mintswarm_domain::tracker::{Cursor, Direction, Login, RepoRole};
use mintswarm_domain::vcs::RepoPath;
use mintswarm_github::{
    CorpusComment, CorpusItem, GitHubReads, Kinds, MAX_PAGES, PER_PAGE, ReadError, Token,
};
use serde_json::Value;

use super::{CorpusSource, Head, Pass, SourceError, StoredView};
use crate::corpus::apply::{Change, CommentMeta, Edge, EdgeKind, ItemRecord};
use crate::corpus::stored::{AuthorRow, sha256_hex, sort_edges};
use crate::corpus::trackers::SyncedTracker;

/// How long a cached permission holds, in seconds.
const AUTHOR_TTL: u64 = 24 * 60 * 60;

/// The bot login the reads are built with; no corpus read uses it.
const UNUSED_BOT: &str = "mintswarm-runner-corpus";

/// The GitHub source of a project's GitHub trackers, tracking and source.
#[derive(Debug)]
pub struct GitHubSource {
    api_base: String,
    token: Token,
    /// The trackers, in the order they are read and numbered.
    targets: Vec<Target>,
    settings: Location,
    factory: FactoryLogins,
    /// Whether [`CorpusSource::changes`] makes a full pass.
    full: bool,
}

/// One tracker the source reads, with its repository's owner and name.
#[derive(Debug)]
struct Target {
    tracker: Tracker,
    owner: String,
    name: String,
}

impl GitHubSource {
    /// The source of `trackers`, read in that order on the API at `api_base` with `token`, taking
    /// its config from the settings location `settings` and judging marker comments by
    /// `factory`'s logins. An empty list, or a locator that is not `owner/name`, is
    /// [`SourceError::Unusable`].
    pub fn new(
        api_base: &str,
        token: Token,
        trackers: &[Tracker],
        settings: &Location,
        factory: FactoryLogins,
    ) -> Result<GitHubSource, SourceError> {
        if trackers.is_empty() {
            return Err(SourceError::Unusable("no tracker to sync".to_owned()));
        }
        let targets = trackers
            .iter()
            .map(|tracker| {
                let (owner, name) = split(&tracker.locator)?;
                Ok(Target {
                    tracker: tracker.clone(),
                    owner: owner.to_owned(),
                    name: name.to_owned(),
                })
            })
            .collect::<Result<_, SourceError>>()?;
        Ok(GitHubSource {
            api_base: api_base.to_owned(),
            token,
            targets,
            settings: settings.clone(),
            factory,
            full: false,
        })
    }

    /// The same source, making a full pass rather than an incremental one.
    pub fn full_pass(self) -> GitHubSource {
        GitHubSource { full: true, ..self }
    }
}

impl CorpusSource for GitHubSource {
    fn changes(&mut self, seq: i64, stored: &dyn StoredView) -> Result<Pass, SourceError> {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| SourceError::Unusable(format!("cannot start the runtime: {error}")))?
            .block_on(self.pass(seq, stored))
    }

    fn snapshot(&mut self) -> Result<Pass, SourceError> {
        Err(SourceError::Unsupported("GitHub"))
    }
}

/// `owner/name` as its owner and name.
fn split(locator: &str) -> Result<(&str, &str), SourceError> {
    locator
        .split_once('/')
        .filter(|(owner, name)| !owner.is_empty() && !name.is_empty() && !name.contains('/'))
        .ok_or_else(|| SourceError::Unusable(format!("{locator} is not owner/name")))
}

/// Map a failed read to [`SourceError::Read`] naming `what`.
fn failed<E: std::error::Error + Send + Sync + 'static>(
    what: impl Into<String>,
) -> impl FnOnce(E) -> SourceError {
    let context = what.into();
    move |error| SourceError::Read {
        context,
        source: Box::new(error),
    }
}

/// Values by item number.
type ByItem<T> = BTreeMap<u64, Vec<T>>;

/// The edges read in one pass, as [`Reads`] holds them.
#[derive(Default)]
struct Edges {
    own_parent: BTreeMap<u64, Option<u64>>,
    subs: BTreeMap<u64, Vec<u64>>,
    blocked: BTreeMap<u64, Vec<u64>>,
}

/// What one pass read from GitHub for one tracker.
struct Reads {
    /// The items in play by number: the listed ones and those of listed comments.
    items: BTreeMap<u64, CorpusItem>,
    /// The comments in play, by item and id.
    comments: BTreeMap<u64, BTreeMap<u64, CorpusComment>>,
    /// The listed items whose own parent was read, with that parent.
    own_parent: BTreeMap<u64, Option<u64>>,
    /// The parents whose sub-issues are known in this pass: read, or none by the summary.
    subs: BTreeMap<u64, Vec<u64>>,
    /// The items whose blocked-by links are known in this pass: read, or none by the summary.
    blocked: BTreeMap<u64, Vec<u64>>,
    /// The item listing's `Date`.
    date: String,
}

/// How one tracker judges whether an author is trusted, design #848 §5.2, by the tracker's role
/// and installation. The permissions are by lower-case login, `true` when the login can write.
#[derive(Debug)]
enum Judge<'a> {
    /// A tracking tracker: listed in `trusted.authors`, or a writer.
    Tracking {
        trusted_authors: &'a [Login],
        writers: HashMap<String, bool>,
    },
    /// A source tracker with an installation: a writer on its repository.
    Source { writers: HashMap<String, bool> },
    /// A source tracker without an installation: by `author_association`, with no permission.
    SourceWithoutInstallation,
}

impl<'a> Judge<'a> {
    /// Whether `tracker`'s judge reads permissions: on a tracking tracker, and on a source with an
    /// installation.
    fn reads_permission(tracker: &Tracker) -> bool {
        tracker.role == TrackerRole::Tracking || tracker.installation_id.is_some()
    }

    /// The judge of `tracker`, with the config's `trusted_authors` and the `writers` read for it.
    fn new(
        tracker: &Tracker,
        trusted_authors: &'a [Login],
        writers: HashMap<String, bool>,
    ) -> Judge<'a> {
        match (tracker.role, &tracker.installation_id) {
            (TrackerRole::Tracking, _) => Judge::Tracking {
                trusted_authors,
                writers,
            },
            (TrackerRole::Source, Some(_)) => Judge::Source { writers },
            (TrackerRole::Source, None) => Judge::SourceWithoutInstallation,
        }
    }

    /// Whether the author `login`, whose item or comment GitHub gives `association`, is trusted.
    fn trusted(&self, login: &Login, association: &AuthorAssociation) -> bool {
        let permission = |writers: &HashMap<String, bool>| {
            writers
                .get(&login.0.to_ascii_lowercase())
                .copied()
                .unwrap_or(false)
                .then_some(RepoRole::Write)
        };
        is_trusted(&match self {
            Judge::Tracking {
                trusted_authors,
                writers,
            } => Evidence::Tracking {
                login,
                trusted_authors,
                permission: permission(writers),
            },
            Judge::Source { writers } => Evidence::Source {
                permission: permission(writers),
            },
            Judge::SourceWithoutInstallation => Evidence::SourceWithoutInstallation { association },
        })
    }
}

/// One tracker's side of a pass: the source and the tracker it reads.
#[derive(Clone, Copy)]
struct OnTracker<'a> {
    source: &'a GitHubSource,
    target: &'a Target,
}

/// What a pass read of one tracker, and how it judges trust.
struct TrackerRead<'a> {
    on: OnTracker<'a>,
    read: Reads,
    judge: Judge<'a>,
    /// The `authors` rows read now.
    authors: Vec<AuthorRow>,
}

impl GitHubSource {
    /// One pass: every read, tracker by tracker, then the comparison with `stored`.
    async fn pass(&self, seq: i64, stored: &dyn StoredView) -> Result<Pass, SourceError> {
        let config = self.read_config().await?;
        let synced = if self.full {
            Vec::new()
        } else {
            stored.trackers()?
        };
        let mut reads_of = Vec::with_capacity(self.targets.len());
        for target in &self.targets {
            let on = OnTracker {
                source: self,
                target,
            };
            let reads = GitHubReads::new(
                &self.api_base,
                &target.owner,
                &target.name,
                config.kinds().clone(),
                Vec::new(),
                Login(UNUSED_BOT.to_owned()),
            )
            .map_err(|error| SourceError::Unusable(error.to_string()))?;
            let since = synced
                .iter()
                .find(|synced| {
                    synced.tracker_key == target.tracker.tracker_key
                        && synced.locator.eq_ignore_ascii_case(&target.tracker.locator)
                })
                .and_then(|synced| synced.since.clone());
            let read = on.read_items(&reads, since, stored).await?;
            let now = parse_utc_seconds(&read.date)
                .ok_or_else(|| SourceError::Unusable(format!("unreadable Date {}", read.date)))?;
            let (writers, authors) = if Judge::reads_permission(&target.tracker) {
                on.read_trust(&reads, &read, stored, now).await?
            } else {
                (HashMap::new(), Vec::new())
            };
            let judge = Judge::new(&target.tracker, &config.trust().authors, writers);
            reads_of.push(TrackerRead {
                on,
                read,
                judge,
                authors,
            });
        }
        let mut planned = Vec::new();
        for tracker in &reads_of {
            planned.extend(
                tracker
                    .on
                    .compare(&tracker.read, stored, &tracker.judge)?
                    .into_values()
                    .flatten(),
            );
        }
        if self.full {
            planned.extend(self.unsynced(stored)?);
        }
        let changes = (seq + 1..)
            .zip(planned)
            .map(|(seq, planned)| planned.numbered(seq))
            .collect();
        let full_pass_at = reads_of
            .first()
            .filter(|_| self.full)
            .map(|first| first.read.date.clone());
        let mut head = Head {
            trackers: Vec::with_capacity(reads_of.len()),
            authors: Vec::new(),
            full_pass_at,
        };
        for TrackerRead {
            on, read, authors, ..
        } in reads_of
        {
            let tracker = &on.target.tracker;
            head.trackers.push(SyncedTracker {
                tracker_key: tracker.tracker_key.clone(),
                locator: tracker.locator.clone(),
                role: tracker.role,
                since: Some(read.date),
            });
            head.authors.extend(
                authors
                    .into_iter()
                    .map(|row| (tracker.tracker_key.clone(), row)),
            );
        }
        Ok(Pass {
            from_seq: seq,
            changes,
            head,
        })
    }

    /// In a full pass, the tombstones of every live document of a tracker that is not one of
    /// this source's, which is no longer synced, in [`StoredView::live_documents`] order.
    fn unsynced(&self, stored: &dyn StoredView) -> Result<Vec<Planned>, SourceError> {
        Ok(stored
            .live_documents()?
            .into_iter()
            .filter(|document| {
                !self
                    .targets
                    .iter()
                    .any(|target| target.tracker.tracker_key == document.tracker_key)
            })
            .map(Planned::Tombstone)
            .collect())
    }

    /// The repository config in `config.yaml` at the head of the settings location's branch.
    async fn read_config(&self) -> Result<RepoConfig, SourceError> {
        let location = &self.settings;
        let (owner, name) = split(&location.repository)?;
        let reads = GitHubReads::new(
            &self.api_base,
            owner,
            name,
            Kinds::issue_types([]),
            Vec::new(),
            Login(UNUSED_BOT.to_owned()),
        )
        .map_err(|error| SourceError::Unusable(error.to_string()))?;
        let repo = reads.repo_reads(&self.token);
        let head = repo
            .branch_head(&location.git_ref)
            .await
            .map_err(failed(format!("the head of {}", location.git_ref.0)))?;
        let path = match location.path.trim_end_matches('/') {
            "" => CONFIG_FILE.to_owned(),
            dir => format!("{dir}/{CONFIG_FILE}"),
        };
        let text = repo
            .read_text(&head, &RepoPath(path.as_bytes().to_vec()))
            .await
            .map_err(failed(format!("{path} at {}", head.0)))?
            .ok_or_else(|| SourceError::Unusable(format!("no {path} at {}", head.0)))?;
        load_repo_config(&text).map_err(|error| SourceError::Unusable(format!("{path}: {error}")))
    }
}

impl OnTracker<'_> {
    /// Steps 2 to 5 of the pass: the listings, the edges, the items of orphan comments and the
    /// comments of retitled items. A full pass confirms what the listings lack instead of steps 4
    /// and 5, and drops every comment whose item is still missing.
    async fn read_items(
        &self,
        reads: &GitHubReads,
        since: Option<String>,
        stored: &dyn StoredView,
    ) -> Result<Reads, SourceError> {
        let token = &self.source.token;
        let listed = reads
            .list_corpus_items(token, since.as_deref())
            .await
            .map_err(failed("the item listing"))?;
        let listed_comments = reads
            .list_corpus_comments(token, since.as_deref())
            .await
            .map_err(failed("the comment listing"))?;
        let mut items: BTreeMap<u64, CorpusItem> = listed
            .items
            .into_iter()
            .map(|item| (item.number.0, item))
            .collect();
        let mut comments: BTreeMap<u64, BTreeMap<u64, CorpusComment>> = BTreeMap::new();
        for comment in listed_comments.comments {
            comments
                .entry(comment.issue.0)
                .or_default()
                .insert(comment.id, comment);
        }
        let mut edges = Edges::default();
        for item in items.values() {
            self.read_edges(reads, item, &mut edges).await?;
        }
        if self.source.full {
            self.confirm_gone(reads, stored, &mut items, &mut comments, &mut edges)
                .await?;
        }
        let Edges {
            own_parent,
            subs,
            mut blocked,
        } = edges;
        let orphans: Vec<u64> = comments
            .keys()
            .copied()
            .filter(|number| !items.contains_key(number))
            .collect();
        if self.source.full {
            for number in orphans {
                comments.remove(&number);
            }
            return Ok(Reads {
                items,
                comments,
                own_parent,
                subs,
                blocked,
                date: listed.date,
            });
        }
        for number in orphans {
            match reads
                .read_corpus_item(token, IssueNumber(number), since.clone().map(Cursor))
                .await
            {
                Ok(read) => {
                    if read.item.blocked_by == 0 {
                        blocked.insert(number, Vec::new());
                    }
                    items.insert(number, read.item);
                    let merged = comments.entry(number).or_default();
                    for comment in read.comments {
                        merged.entry(comment.id).or_insert(comment);
                    }
                }
                Err(ReadError::NotFound { .. }) => {
                    comments.remove(&number);
                }
                Err(error) => return Err(failed(format!("item #{number}"))(error)),
            }
        }
        let key = &self.target.tracker.tracker_key;
        let mut retitled = Vec::new();
        for (&number, item) in &items {
            if let Some(stored) = stored.item(key, &IssueNumber(number))?
                && !stored.deleted
                && stored.record.fields.title != item.title
            {
                retitled.push(number);
            }
        }
        for number in retitled {
            let read = reads
                .read_corpus_item(token, IssueNumber(number), None)
                .await
                .map_err(failed(format!("the comments of #{number}")))?;
            let merged = comments.entry(number).or_default();
            for comment in read.comments {
                merged.entry(comment.id).or_insert(comment);
            }
        }
        Ok(Reads {
            items,
            comments,
            own_parent,
            subs,
            blocked,
            date: listed.date,
        })
    }

    /// Step 3 of the pass for `item`: its parent and sub-issues when its summary reports
    /// sub-issues, and its blocked-by links when it reports any, into `edges`; none of either
    /// otherwise.
    async fn read_edges(
        &self,
        reads: &GitHubReads,
        item: &CorpusItem,
        edges: &mut Edges,
    ) -> Result<(), SourceError> {
        let number = item.number.0;
        if item.sub_issues > 0 {
            let (parent, children) = self.read_links(reads, number).await?;
            edges.own_parent.insert(number, parent);
            edges.subs.insert(number, children);
        } else {
            edges.subs.insert(number, Vec::new());
        }
        if item.blocked_by > 0 {
            let dependencies = reads
                .read_dependencies(
                    &self.source.token,
                    IssueNumber(number),
                    Direction::BlockedBy,
                )
                .await
                .map_err(failed(format!("the blocked-by links of #{number}")))?;
            let same_repo = dependencies
                .iter()
                .filter(|dependency| {
                    dependency
                        .repository
                        .eq_ignore_ascii_case(&self.target.tracker.locator)
                })
                .map(|dependency| dependency.number.0)
                .collect();
            edges.blocked.insert(number, same_repo);
        } else {
            edges.blocked.insert(number, Vec::new());
        }
        Ok(())
    }

    /// In a full pass, the direct reads that confirm what the listings lack, since a listing
    /// that pages by offset can skip a live entry when another is deleted during it. By item
    /// number, each item of this tracker with a live document that the item listing lacks, and
    /// each listed item with a live comment document that the comment listing lacks, is read with
    /// all its comments. A missing item that reads back in this repository under its number is
    /// kept as read, with its edges read as a listed item's are; a listed item's comments that
    /// read back are kept. A 404 or 410, or a reply naming another repository or number, confirms
    /// nothing, so what the listings lack stays gone.
    async fn confirm_gone(
        &self,
        reads: &GitHubReads,
        stored: &dyn StoredView,
        items: &mut BTreeMap<u64, CorpusItem>,
        comments: &mut BTreeMap<u64, BTreeMap<u64, CorpusComment>>,
        edges: &mut Edges,
    ) -> Result<(), SourceError> {
        let mut unconfirmed = BTreeSet::new();
        for document in stored.live_documents()? {
            if document.tracker_key != self.target.tracker.tracker_key {
                continue;
            }
            let number = document.number.0;
            let lacking = match document.part {
                _ if !items.contains_key(&number) => true,
                Part::Comment(id) => comments
                    .get(&number)
                    .is_none_or(|listed| !listed.contains_key(&id)),
                _ => false,
            };
            if lacking {
                unconfirmed.insert(number);
            }
        }
        for number in unconfirmed {
            let read = match reads
                .read_corpus_item(&self.source.token, IssueNumber(number), None)
                .await
            {
                Ok(read) if self.lives_here(&read.item, number) => read,
                Ok(_)
                | Err(ReadError::NotFound { .. })
                | Err(ReadError::Status { status: 410, .. }) => continue,
                Err(error) => return Err(failed(format!("item #{number}"))(error)),
            };
            if let Entry::Vacant(missing) = items.entry(number) {
                self.read_edges(reads, &read.item, edges).await?;
                missing.insert(read.item);
            }
            let merged = comments.entry(number).or_default();
            for comment in read.comments {
                merged.entry(comment.id).or_insert(comment);
            }
        }
        Ok(())
    }

    /// Whether `item`, read as item `number`, is still that item of this tracker's repository:
    /// the same number, and an `html_url` naming this repository, ASCII case-insensitively. A
    /// transferred issue reads back under another repository.
    fn lives_here(&self, item: &CorpusItem, number: u64) -> bool {
        let repository = item
            .url
            .split_once("://")
            .and_then(|(_, rest)| rest.split_once('/'))
            .and_then(|(_, path)| {
                let mut segments = path.split('/');
                Some((segments.next()?, segments.next()?))
            });
        item.number.0 == number
            && repository.is_some_and(|(owner, name)| {
                owner.eq_ignore_ascii_case(&self.target.owner)
                    && name.eq_ignore_ascii_case(&self.target.name)
            })
    }

    /// Item `number`'s parent and sub-issues in this repository, from the raw replies: a link
    /// whose `repository_url` names another repository is skipped, since an edge's target is
    /// always on this tracker.
    async fn read_links(
        &self,
        reads: &GitHubReads,
        number: u64,
    ) -> Result<(Option<u64>, Vec<u64>), SourceError> {
        let token = &self.source.token;
        let parent = match reads
            .read_parent_reply(token, IssueNumber(number))
            .await
            .map_err(failed(format!("the parent of #{number}")))?
        {
            Some(reply) => self.same_repo(&reply, &format!("the parent of #{number}"))?,
            None => None,
        };
        let what = format!("the sub-issues of #{number}");
        let path = format!("issues/{number}/sub_issues");
        let mut children = Vec::new();
        for page in 1..=MAX_PAGES {
            let raw = reads
                .read_raw_page(token, &path, page)
                .await
                .map_err(failed(what.clone()))?;
            let reply: Value = serde_json::from_slice(&raw)
                .map_err(|_| SourceError::Unusable(format!("{what}: the reply is not JSON")))?;
            let entries = reply
                .as_array()
                .ok_or_else(|| SourceError::Unusable(format!("{what}: the reply is not a list")))?;
            for entry in entries {
                children.extend(self.same_repo(entry, &what)?);
            }
            if entries.len() < PER_PAGE {
                return Ok((parent, children));
            }
        }
        Err(SourceError::Unusable(format!(
            "{what}: more than {MAX_PAGES} pages"
        )))
    }

    /// The number of the issue `entry` when its `repository_url` names this tracker's
    /// repository, ASCII case-insensitively, and `None` for another repository. An entry without
    /// a number or a `repository_url` is [`SourceError::Unusable`].
    fn same_repo(&self, entry: &Value, what: &str) -> Result<Option<u64>, SourceError> {
        let number = entry.get("number").and_then(Value::as_u64);
        let repository = entry
            .get("repository_url")
            .and_then(Value::as_str)
            .and_then(|url| url.split_once("/repos/"))
            .map(|(_, repository)| repository.trim_end_matches('/'));
        match (number, repository) {
            (Some(number), Some(repository)) => Ok(repository
                .eq_ignore_ascii_case(&self.target.tracker.locator)
                .then_some(number)),
            _ => Err(SourceError::Unusable(format!(
                "{what}: an entry names no number or repository"
            ))),
        }
    }

    /// Step 6 of the pass, on a tracker whose judge reads permissions: whether each author login
    /// in play can write on this tracker's repository, by lower-case login, from this tracker's
    /// `authors` cache or read now, and the rows read now.
    async fn read_trust(
        &self,
        reads: &GitHubReads,
        read: &Reads,
        stored: &dyn StoredView,
        now: u64,
    ) -> Result<(HashMap<String, bool>, Vec<AuthorRow>), SourceError> {
        let cached: HashMap<String, AuthorRow> = stored
            .authors(&self.target.tracker.tracker_key)?
            .into_iter()
            .map(|row| (row.login.clone(), row))
            .collect();
        let logins: BTreeSet<String> = read
            .items
            .values()
            .map(|item| &item.author)
            .chain(read.comments.values().flatten().map(|(_, c)| &c.author))
            .map(|login| login.0.to_ascii_lowercase())
            .collect();
        let (mut trust, mut rows) = (HashMap::new(), Vec::new());
        for login in logins {
            let fresh = cached.get(&login).filter(|row| {
                parse_utc_seconds(&row.read_at)
                    .is_some_and(|at| at.saturating_add(AUTHOR_TTL) > now)
            });
            let can_write = match fresh {
                Some(row) => row.trusted,
                None => {
                    let role = reads
                        .read_permission(&self.source.token, &Login(login.clone()))
                        .await
                        .map_err(failed(format!("the permission of {login}")))?;
                    rows.push(AuthorRow {
                        login: login.clone(),
                        trusted: role.can_write(),
                        read_at: read.date.clone(),
                    });
                    role.can_write()
                }
            };
            trust.insert(login, can_write);
        }
        Ok((trust, rows))
    }

    /// The changes the pass's reads of this tracker make against `stored`, judged by `judge`,
    /// not yet numbered, by item number.
    fn compare(
        &self,
        read: &Reads,
        stored: &dyn StoredView,
        judge: &Judge<'_>,
    ) -> Result<ByItem<Planned>, SourceError> {
        let key = &self.target.tracker.tracker_key;
        let gone = self.gone(read, stored)?;
        let listed_by: BTreeMap<u64, u64> = read
            .subs
            .iter()
            .flat_map(|(&parent, children)| children.iter().map(move |&child| (child, parent)))
            .collect();
        let parent_of = |number: u64, stored_parent: Option<u64>| -> Option<u64> {
            if let Some(&parent) = listed_by.get(&number) {
                return Some(parent);
            }
            if let Some(&own) = read.own_parent.get(&number) {
                return own;
            }
            if self.source.full {
                return None;
            }
            stored_parent.filter(|parent| !read.subs.contains_key(parent))
        };
        let mut planned: BTreeMap<u64, Vec<Planned>> = BTreeMap::new();
        for (&number, item) in &read.items {
            let issue = IssueNumber(number);
            let stored_item = stored.item(key, &issue)?;
            let stored_edges = stored_item
                .as_ref()
                .map(|stored| stored.record.edges.clone())
                .unwrap_or_default();
            let parent = parent_of(number, edge_target(&stored_edges, EdgeKind::Parent).next());
            let blocked_by: Vec<u64> = match read.blocked.get(&number) {
                Some(blocked) => blocked.clone(),
                None => edge_target(&stored_edges, EdgeKind::BlockedBy).collect(),
            };
            let facts = self.item_facts(item, judge, parent, &blocked_by)?;
            let comments: Vec<&CorpusComment> = read
                .comments
                .get(&number)
                .map(|comments| comments.values().collect())
                .unwrap_or_default();
            let comment_facts: Vec<CommentFacts> = comments
                .iter()
                .map(|comment| CommentFacts {
                    id: comment.id,
                    author: comment.author.clone(),
                    author_is_bot: comment.author_is_bot,
                    author_trusted: judge.trusted(&comment.author, &comment.author_association),
                    body: comment.body.clone(),
                    created_at: comment.created_at.clone(),
                })
                .collect();
            let documents = documents(&facts, &comment_facts, &self.source.factory);
            let Some(fields) = documents.first().map(|document| document.fields.clone()) else {
                continue;
            };
            let mut edges: Vec<Edge> = parent
                .map(|target| self.edge(EdgeKind::Parent, target))
                .into_iter()
                .chain(
                    blocked_by
                        .iter()
                        .map(|&target| self.edge(EdgeKind::BlockedBy, target)),
                )
                .collect();
            sort_edges(&mut edges);
            let record = ItemRecord {
                tracker_key: key.clone(),
                number: issue.clone(),
                fields,
                url: item.url.clone(),
                author_trusted: facts.author_trusted,
                edges,
            };
            let entry = planned.entry(number).or_default();
            if stored_item
                .as_ref()
                .is_none_or(|stored| stored.deleted || stored.record != record)
            {
                entry.push(Planned::Item(record));
            }
            let mut kept = BTreeSet::new();
            for document in documents {
                kept.insert(document.key.part);
                if changed(&document, stored)? {
                    let meta =
                        match document.key.part {
                            Part::Comment(id) => comments
                                .iter()
                                .find(|comment| comment.id == id)
                                .map(|comment| CommentMeta {
                                    author: comment.author.0.clone(),
                                    created_at: comment.created_at.clone(),
                                }),
                            _ => None,
                        };
                    entry.push(Planned::Upsert(document, meta));
                }
            }
            for comment in comments {
                let part = Part::Comment(comment.id);
                if kept.contains(&part) {
                    continue;
                }
                let document = DocumentKey {
                    tracker_key: key.clone(),
                    number: issue.clone(),
                    part,
                };
                if stored
                    .document(&document)?
                    .is_some_and(|stored| !stored.deleted)
                {
                    entry.push(Planned::Tombstone(document));
                }
            }
        }
        let mut others = BTreeSet::new();
        for (parent, children) in &read.subs {
            others.extend(children.iter().copied());
            others.extend(
                stored
                    .children(key, &IssueNumber(*parent))?
                    .into_iter()
                    .map(|child| child.0),
            );
        }
        for number in others {
            if read.items.contains_key(&number) || gone.contains_key(&number) {
                continue;
            }
            let Some(stored_item) = stored.item(key, &IssueNumber(number))? else {
                continue;
            };
            if stored_item.deleted {
                continue;
            }
            let old = stored_item.record;
            let parent = parent_of(number, edge_target(&old.edges, EdgeKind::Parent).next());
            let mut edges: Vec<Edge> = old
                .edges
                .iter()
                .filter(|edge| edge.kind != EdgeKind::Parent)
                .cloned()
                .chain(parent.map(|target| self.edge(EdgeKind::Parent, target)))
                .collect();
            sort_edges(&mut edges);
            if edges != old.edges {
                planned
                    .entry(number)
                    .or_default()
                    .push(Planned::Item(ItemRecord { edges, ..old }));
            }
        }
        for (number, tombstones) in gone {
            planned
                .entry(number)
                .or_default()
                .extend(tombstones.into_iter().map(Planned::Tombstone));
        }
        Ok(planned)
    }

    /// In a full pass, the live documents the listings no longer return, by item number: every
    /// one of an item the item listing lacks, and each comment of a listed item that the comment
    /// listing lacks, of this tracker only. An incremental pass finds nothing gone.
    fn gone(
        &self,
        read: &Reads,
        stored: &dyn StoredView,
    ) -> Result<ByItem<DocumentKey>, SourceError> {
        let mut gone: ByItem<DocumentKey> = BTreeMap::new();
        if !self.source.full {
            return Ok(gone);
        }
        for document in stored.live_documents()? {
            if document.tracker_key != self.target.tracker.tracker_key {
                continue;
            }
            let number = document.number.0;
            let listed = read.items.contains_key(&number);
            let unlisted_comment = match document.part {
                Part::Comment(id) => read
                    .comments
                    .get(&number)
                    .is_none_or(|comments| !comments.contains_key(&id)),
                _ => false,
            };
            if !listed || unlisted_comment {
                gone.entry(number).or_default().push(document);
            }
        }
        Ok(gone)
    }

    /// The domain facts of `item`.
    fn item_facts(
        &self,
        item: &CorpusItem,
        judge: &Judge<'_>,
        parent: Option<u64>,
        blocked_by: &[u64],
    ) -> Result<ItemFacts, SourceError> {
        let item_type = if item.pull_request.is_some() {
            Some(ItemType::PullRequest)
        } else if let Some(kind) = item.issue_type {
            Some(ItemType::from(kind))
        } else {
            match item.type_name.as_deref() {
                Some(name) if name.eq_ignore_ascii_case("idea") => Some(ItemType::Idea),
                Some(name) if name.eq_ignore_ascii_case("decision") => Some(ItemType::Decision),
                _ => None,
            }
        };
        let merged = item
            .pull_request
            .as_ref()
            .is_some_and(|pull| pull.merged_at.is_some());
        let state = if merged {
            ItemState::Merged
        } else if item.open {
            ItemState::Open
        } else {
            ItemState::Closed
        };
        let status = Status::new(item_type, state)
            .map_err(|error| SourceError::Unusable(format!("#{}: {error}", item.number.0)))?;
        Ok(ItemFacts {
            tracker_key: self.target.tracker.tracker_key.clone(),
            role: self.target.tracker.role,
            number: item.number.clone(),
            title: item.title.clone(),
            body: item.body.clone(),
            status,
            labels: item.labels.clone(),
            milestone: item.milestone.clone(),
            author: item.author.clone(),
            author_trusted: judge.trusted(&item.author, &item.author_association),
            url: item.url.clone(),
            created_at: item.created_at.clone(),
            closed_at: item.closed_at.clone(),
            parent: parent.map(IssueNumber),
            blocked_by: blocked_by.iter().copied().map(IssueNumber).collect(),
            decision_state: None,
        })
    }

    /// An edge of `kind` to `target` on this tracker.
    fn edge(&self, kind: EdgeKind, target: u64) -> Edge {
        Edge {
            kind,
            target_tracker: self.target.tracker.tracker_key.clone(),
            target_number: IssueNumber(target),
        }
    }
}

/// The target numbers of `edges` of `kind`.
fn edge_target(edges: &[Edge], kind: EdgeKind) -> impl Iterator<Item = u64> + '_ {
    edges
        .iter()
        .filter(move |edge| edge.kind == kind)
        .map(|edge| edge.target_number.0)
}

/// Whether `document` differs from what `stored` holds: missing, deleted, or another text or
/// chunk hash.
fn changed(document: &Document, stored: &dyn StoredView) -> Result<bool, SourceError> {
    let Some(held) = stored.document(&document.key)? else {
        return Ok(true);
    };
    let chunks: Vec<String> = document
        .chunks()
        .iter()
        .map(|chunk| sha256_hex(chunk))
        .collect();
    Ok(held.deleted
        || held.text_sha256 != sha256_hex(&document.text)
        || held.chunk_sha256 != chunks)
}

/// A change before it is numbered.
#[derive(Debug)]
enum Planned {
    Item(ItemRecord),
    Upsert(Document, Option<CommentMeta>),
    Tombstone(DocumentKey),
}

impl Planned {
    /// The change, numbered `seq`.
    fn numbered(self, seq: i64) -> Change {
        match self {
            Planned::Item(item) => Change::Item { seq, item },
            Planned::Upsert(document, comment) => Change::Upsert {
                seq,
                document,
                comment,
            },
            Planned::Tombstone(key) => Change::Tombstone { seq, key },
        }
    }
}

#[cfg(test)]
mod tests {
    use base64::Engine as _;
    use mintswarm_domain::hosting::Host;
    use mintswarm_domain::ids::{InstallationId, MappingName, TrackerKey};
    use mintswarm_domain::vcs::BranchName;
    use mintswarm_github::test_fixtures::responder::Responder;
    use serde_json::json;

    use super::*;
    use crate::corpus::source::EmptyCorpus;

    const ASSOCIATIONS: [&str; 6] = ["OWNER", "MEMBER", "COLLABORATOR", "CONTRIBUTOR", "NONE", ""];

    fn tracker(key: &str, role: TrackerRole, installation: Option<i64>) -> Tracker {
        Tracker {
            tracker_key: TrackerKey::new(key).unwrap(),
            kind: Host::Github,
            locator: "acme-up/widgets".to_owned(),
            field_account: None,
            installation_id: installation.map(InstallationId),
            role,
            mapping: MappingName::new("default").unwrap(),
            target: None,
        }
    }

    fn login(name: &str) -> Login {
        Login(name.to_owned())
    }

    fn writers(names: &[&str]) -> HashMap<String, bool> {
        names
            .iter()
            .map(|name| ((*name).to_owned(), true))
            .collect()
    }

    #[test]
    fn a_listed_login_is_trusted_on_a_tracking_tracker_without_permission() {
        let listed = [login("Owner")];
        let judge = Judge::new(
            &tracker("widgets", TrackerRole::Tracking, None),
            &listed,
            HashMap::new(),
        );
        let none = AuthorAssociation::parse("NONE");
        assert!(judge.trusted(&login("owner"), &none));
        assert!(!judge.trusted(&login("outsider"), &none));
    }

    #[test]
    fn a_source_with_an_installation_trusts_writers_only() {
        let listed = [login("owner")];
        let source = tracker("upstream", TrackerRole::Source, Some(7));
        assert!(Judge::reads_permission(&source));
        let judge = Judge::new(&source, &listed, writers(&["writer"]));
        for association in ASSOCIATIONS {
            let association = AuthorAssociation::parse(association);
            assert!(!judge.trusted(&login("owner"), &association));
            assert!(judge.trusted(&login("Writer"), &association));
        }
    }

    #[test]
    fn a_source_without_an_installation_trusts_by_author_association() {
        let listed = [login("owner")];
        let judge = Judge::new(
            &tracker("upstream", TrackerRole::Source, None),
            &listed,
            writers(&["owner", "writer"]),
        );
        for (association, trusted) in ASSOCIATIONS
            .into_iter()
            .zip([true, true, true, false, false, false])
        {
            for name in ["owner", "writer", "outsider"] {
                assert_eq!(
                    judge.trusted(&login(name), &AuthorAssociation::parse(association)),
                    trusted,
                    "{name} {association:?}"
                );
            }
        }
    }

    #[test]
    fn a_source_without_an_installation_never_consults_a_permission() {
        let source = tracker("upstream", TrackerRole::Source, None);
        assert!(!Judge::reads_permission(&source));
        assert!(matches!(
            Judge::new(&source, &[], writers(&["writer"])),
            Judge::SourceWithoutInstallation
        ));
        assert!(Judge::reads_permission(&tracker(
            "widgets",
            TrackerRole::Tracking,
            None
        )));
    }

    const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";

    const CONFIG: &str = "tracker:
  kinds:
    source: issue_types
    implementation: { issue_type: Task }
  ingest:
    trusted:
      authors: [owner]
components:
  widgets: { paths: [\"src/**\"] }
pipeline:
  plan:
    approval:
      mode: human
      limits: { files: 10, lines: 500, new_files: 3 }
  plan-review: { max_rounds: 3 }
  design-review: { max_rounds: 3 }
  decomposition-review: { max_rounds: 3 }
  review: { max_rounds: 5 }
  landing:
    mode: human
    footprint: { lines_factor: 1.5 }
";

    /// The recorded items #185, #186 and #170 of the sync tests, moved to `acme-up/widgets`.
    fn items() -> Value {
        let text = include_str!("../../../tests/fixtures/corpus-sync/items.json")
            .replace("acme/widgets", "acme-up/widgets");
        let mut items: Value = serde_json::from_str(&text).unwrap();
        items
            .as_array_mut()
            .unwrap()
            .retain(|item| item["number"] != 180);
        items
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_source_with_an_installation_is_judged_by_permission_on_its_repository() {
        let github = Responder::start().await;
        let date = "Mon, 01 Jan 2001 00:00:00 GMT";
        github.reply(
            200,
            json!({ "name": "main", "commit": { "sha": HEAD } }).to_string(),
        );
        github.reply(
            200,
            json!({
                "type": "file",
                "encoding": "base64",
                "size": CONFIG.len(),
                "content": base64::engine::general_purpose::STANDARD.encode(CONFIG),
            })
            .to_string(),
        );
        github.reply_with(200, &[("Date", date)], items().to_string());
        github.reply_with(200, &[("Date", date)], "[]".to_owned());
        // outsider (CONTRIBUTOR) can write; owner (OWNER, listed) and passer-by (NONE) cannot.
        for level in ["write", "read", "read"] {
            github.reply(
                200,
                json!({ "permission": level, "role_name": level }).to_string(),
            );
        }
        let upstream = tracker("upstream", TrackerRole::Source, Some(7));
        let settings = Location {
            host: Host::Github,
            repository: "acme/widgets".to_owned(),
            git_ref: BranchName("main".to_owned()),
            path: ".mintswarm".to_owned(),
            installation_id: None,
        };
        let mut source = GitHubSource::new(
            &github.base,
            Token::new("ghs_t0ken".to_owned(), 0),
            &[upstream],
            &settings,
            FactoryLogins::default(),
        )
        .unwrap();
        let pass = tokio::task::spawn_blocking(move || source.changes(0, &EmptyCorpus))
            .await
            .unwrap()
            .unwrap();

        let trusted: BTreeMap<u64, bool> = pass
            .changes
            .iter()
            .filter_map(|change| match change {
                Change::Item { item, .. } => {
                    assert_eq!(item.tracker_key.as_str(), "upstream");
                    Some((item.number.0, item.author_trusted))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            trusted,
            BTreeMap::from([(170, false), (185, false), (186, true)])
        );
        let permissions: Vec<String> = github
            .requests()
            .into_iter()
            .map(|request| request.path)
            .filter(|path| path.contains("/collaborators/"))
            .collect();
        assert_eq!(
            permissions,
            [
                "/repos/acme-up/widgets/collaborators/outsider/permission",
                "/repos/acme-up/widgets/collaborators/owner/permission",
                "/repos/acme-up/widgets/collaborators/passer-by/permission",
            ]
        );
        let authors: Vec<(&str, &str, bool)> = pass
            .head
            .authors
            .iter()
            .map(|(key, row)| (key.as_str(), row.login.as_str(), row.trusted))
            .collect();
        assert_eq!(
            authors,
            [
                ("upstream", "outsider", true),
                ("upstream", "owner", false),
                ("upstream", "passer-by", false),
            ]
        );
    }
}
