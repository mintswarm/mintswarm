//! Pure rules shared by the runner and the plane.
//!
//! - [`field`] and [`size`]: how a value is written to a tracker field, how a read is
//!   interpreted, what counts as drift, and how a size is resolved.
//! - The building blocks the ported Python tools rest on, each matching its Python helper:
//!   - [`glob`]: path globs with the plan floor's semantics;
//!   - [`json`]: the strict JSON reader and a writer that reproduces `json.dumps` byte for byte;
//!   - [`markdown`]: headings, sections and fenced blocks, in both of the tools' fence dialects;
//!   - [`py`]: Python's string semantics, `repr()`, `str.lower()` and reasons cut to one line;
//!   - [`binding`]: sha256 digests and the bindings of files to them;
//!   - [`exit`]: the 0, 1 and 2 exit-code contract;
//!   - [`io_phrase`]: the fixed phrases for a file that cannot be read or written.
//! - [`output`]: a stage's reply, its one output document opened by the frontmatter whose header
//!   is the stage result, captured from its final reply or a Claude Code transcript as both
//!   savers capture it, and the stage-aware checks on the outcome.
//! - [`frontmatter`]: the one reader of a stage artefact's frontmatter, which splits a document
//!   at its `---` lines and reads the block as its kind's, and the renderers of its data keys
//!   for people, such as the questions as `## Questions` bullets and an assessment's envelope as
//!   its Confidence, Hard triggers and Doubt lines.
//! - [`related`]: the relation stop rule, the `duplicate` and `contradicts` rows of a related
//!   list that no `must_decide` question names, which the floors and `tool related check` share,
//!   and the relation write's link planner, the blocked-by and sub-issue links an approved
//!   artefact asks for, held to the links read, which `tool related write` writes.
//! - [`plan_floor`]: the plan floor, `plan-approval/floor.py`'s rules over a sha256-bound input
//!   bundle.
//! - [`decomposition_floor`]: the decomposition floor, `decomposition-approval/floor.py`'s
//!   structure rules over a sha256-bound decomposition, issue document and base config.
//! - [`children`]: a decomposition's children as tracker issues, the key, sibling, cycle and
//!   section checks the decomposition floor shares, the renderer of each child's title, body,
//!   type and labels, and the approval sentence its key line reads from the record.
//! - [`landing_floor`]: the landing floor, `landing/floor.py`'s rules over a sha256-bound input
//!   bundle, with the line-limit evidence.
//! - [`plan_decision`]: the plan-approval decision, `plan-approval/decision.py`'s two layers and
//!   mode over the same bundle, with the `decision.json` record.
//! - [`landing_judgement`]: the landing decision's judgement layer, the landing document's
//!   frontmatter envelope read with the landing triggers, and the judged decision on the landing threshold.
//! - [`landing_decision`]: the landing decision, `landing/decision.py`'s floor verdict held to its
//!   bindings, judgement layer and landing mode, with the `landing.json` record and its comment.
//! - [`check_verdict`]: the outcome of the pipeline built-in `check_verdict`, from the approval
//!   mode, the threshold, the judge's verdict and the subjects that need a safe one.
//! - [`landing_facts`]: the landing facts, `landing/collect-facts.py assemble`'s rules over the
//!   saved GitHub pages of a pull request, its kept rounds and the session's arguments.
//! - [`cla`]: the CLA check, who must sign a pull request, which version each needs and who has
//!   signed, from a PR snapshot, the `contributions.cla` configuration and the plane's records.
//! - [`pr_labels`]: the pull request labelling rule, the component and band labels a factory PR
//!   should carry.
//! - [`gate_select`]: the gate selection rule, which `pipeline.gates.run` entries a change can
//!   affect and why, with the gates.json document that carries the selection.
//! - [`gate_paths`]: the gate paths rule, the paths a gate's command loads that its `paths` do
//!   not cover, the package names that name no workspace member, and the reads of each crate's
//!   Rust sources that leave the crate.
//! - [`experimental`]: the experimental dependency rule, the paths a file outside the experimental
//!   folders names inside one of them.
//! - [`readiness`]: the readiness check, `readiness/check.py`'s static signals over a commit's
//!   tree and config, with its gate-command grammar, verdict and printed lines.
//! - [`guideline_pack`]: the guideline pack rules of `defaults/packs/README.md` over a pack root's
//!   entries, the version rule over each pack's history, and the single-pass render.
//! - [`render`]: the plan-approval comment bodies, the Commands section, the decision records,
//!   answers, set-backs, merge records and the shadow decision line, and the confinement of model,
//!   session and user text in them.
//! - [`template`]: Jinja templates from in-memory pack and project files, rendered over data
//!   escaped on entry, with the `raw`, `prose` and `code` filters and faults that never quote
//!   the data.
//! - [`command`]: the approve, changes, reject and help commands a comment gives, the hints for near
//!   misses, and the digest an approval package binds.
//! - [`reply`]: the text form of a person's reply to an item's question sets, read into the same
//!   reply as the structured form, with every fault at its line.
//! - [`approver`]: the tracker issue's owner up its parent chain, whether a sender is its
//!   approver, and whether a pull request's approvals cover its CODEOWNERS approval groups.
//! - [`activity`]: the activity a tool call belongs to, by the default and project activity
//!   rules, with the shell normaliser that finds a command's program.
//! - [`trail`]: the GitHub trail's facts for the fact backfill's GitHub pass, each comment read
//!   by its record form, with the live writers' ids and the write rule that makes a rerun write
//!   nothing; [`branch`]: the factory branch rule, the issue a `mintswarm/<N>-<slug>` branch
//!   names, which the keeper shares.
//! - [`decision_facts`]: a decision's request with its wait, and the decision taken with the
//!   `human` wait span, from the facts recorded about the item, which `tool fact request`,
//!   `tool fact decision` and the plane's merge share.
//! - [`root_fact`]: an item's root span, from the issue's creation to its landing, with its
//!   parent link, which `tool fact root` and the plane's merge share.
//! - [`run_facts`]: the spans of one stage run, built from the [`output::harvest`] of its
//!   transcript, its started record, its outcome and the activity rules.
//! - [`metrics`]: the metrics ledger, the facts of a journal read folded into one copy each, the
//!   per-item view, the figures each derived by one documented definition, their window
//!   attribution, and the Markdown, JSON Lines and CSV reports `tool metrics report` prints.
//! - `test_fixtures`, behind the `test-fixtures` feature: the fixtures under `tests/fixtures/`
//!   that other crates' tests read, such as the owner cases of the [`approver`] walk.
//!
//! Nothing here does I/O or records anything; callers supply what was read and act on the
//! result.

pub mod activity;
pub mod approver;
pub mod binding;
pub mod branch;
pub mod check_verdict;
pub mod children;
pub mod cla;
pub mod command;
pub mod decision_facts;
pub mod decomposition_floor;
pub mod exit;
pub mod experimental;
pub mod field;
pub mod frontmatter;
pub mod gate_paths;
pub mod gate_select;
pub mod glob;
pub mod guideline_pack;
pub mod io_phrase;
pub mod json;
pub mod landing_decision;
pub mod landing_facts;
pub mod landing_floor;
pub mod landing_judgement;
pub mod markdown;
pub mod metrics;
pub mod output;
pub mod plan_decision;
pub mod plan_floor;
pub mod pr_labels;
pub mod py;
pub mod readiness;
pub mod related;
pub mod render;
pub mod reply;
pub mod root_fact;
pub mod run_facts;
pub mod size;
pub mod template;
#[cfg(feature = "test-fixtures")]
pub mod test_fixtures;
pub mod trail;
