//! The `xref-verify` task: checks, on a scratch pair of public repositories (an upstream and
//! its fork), which forms of reference written on the fork create a cross-reference event on
//! the upstream issue they name.
//!
//! The matrix is five surfaces (`issue_body`, `comment`, `pr_title`, `pr_body`,
//! `commit_message`) by four forms, each a code span naming an upstream target `U#N` with web
//! URL `html_url`:
//!
//! - `plain_span`: `` `U#N` ``;
//! - `url_span`: `` `html_url` ``;
//! - `link_text_span`: `` [`U#N`](F) ``, linking to the fork's own web URL `F`;
//! - `task_list_span`: `` - [ ] `U#N` `` on its own line (literally, in a title).
//!
//! Each surface also carries a control, a raw `U#N`. Every cell and control names its own
//! upstream target issue, 25 in all, so each event is attributed by its target alone. The cells
//! are written from the fork: five fork issues, one fork issue with five comments, five
//! fork-internal pull requests each carrying one title and one body, and five chained commits
//! on one branch outside any pull request, the form in each message body.
//!
//! A target is linked when its timeline holds a `cross-referenced` event, or a `referenced`
//! event with a commit. The timelines are read every 15 seconds until every target is linked or
//! `--wait` seconds (at most [`MAX_WAIT`]) have passed. A surface whose control is not linked is unobserved, and the
//! run is inconclusive when any surface is; otherwise it is conclusive. The JSON report goes to
//! `--report` and a markdown table is appended to `--summary`. Everything the run created is
//! closed or deleted once writing has started, even after an error.
//!
//! The token is read only from `XREF_VERIFY_TOKEN`. The exit code is 0 for a conclusive run, 1
//! for an inconclusive one (after the report is written) or any error, and 2 for a usage error.

use std::fmt::Write as _;
use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;

pub mod github;

use github::{Client, Clock, Transport};

/// The only environment variable the token is read from.
pub const TOKEN_VARIABLE: &str = "XREF_VERIFY_TOKEN";

/// The gap between two reads of the timelines.
pub const POLL_INTERVAL: Duration = Duration::from_secs(15);

/// The longest `--wait`, in seconds: well inside the workflow's 60-minute job timeout, so the
/// build, the paced writes, cleanup and the report still fit after the wait.
pub const MAX_WAIT: u64 = 2400;

/// The task's arguments.
#[derive(Debug, PartialEq, Eq)]
pub struct Options {
    /// The REST API's base URL.
    pub api: String,
    /// The upstream repository, `owner/repo`.
    pub upstream: String,
    /// The fork, `owner/repo`.
    pub fork: String,
    /// The tag naming this run's targets, carriers and branches.
    pub run_tag: String,
    /// How long to wait for timeline events, in seconds, at most [`MAX_WAIT`].
    pub wait: u64,
    /// The JSON report's path.
    pub report: PathBuf,
    /// The markdown summary's path, appended to.
    pub summary: PathBuf,
}

/// A place on the fork a reference can be written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Surface {
    IssueBody,
    Comment,
    PrTitle,
    PrBody,
    CommitMessage,
}

impl Surface {
    /// Every surface, in report order.
    pub const ALL: [Surface; 5] = [
        Surface::IssueBody,
        Surface::Comment,
        Surface::PrTitle,
        Surface::PrBody,
        Surface::CommitMessage,
    ];

    /// The surface's name in the report.
    pub fn name(self) -> &'static str {
        match self {
            Surface::IssueBody => "issue_body",
            Surface::Comment => "comment",
            Surface::PrTitle => "pr_title",
            Surface::PrBody => "pr_body",
            Surface::CommitMessage => "commit_message",
        }
    }
}

/// A code-span form of reference.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Form {
    Plain,
    Url,
    LinkText,
    TaskList,
}

impl Form {
    /// Every form, in report order.
    pub const ALL: [Form; 4] = [Form::Plain, Form::Url, Form::LinkText, Form::TaskList];

    /// The form's name in the report.
    pub fn name(self) -> &'static str {
        match self {
            Form::Plain => "plain_span",
            Form::Url => "url_span",
            Form::LinkText => "link_text_span",
            Form::TaskList => "task_list_span",
        }
    }
}

/// What one cell of a surface writes: a form, or the raw control.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Probe {
    Form(Form),
    Control,
}

impl Probe {
    /// The four forms, then the control.
    pub const ALL: [Probe; 5] = [
        Probe::Form(Form::Plain),
        Probe::Form(Form::Url),
        Probe::Form(Form::LinkText),
        Probe::Form(Form::TaskList),
        Probe::Control,
    ];

    /// The probe's name: the form's, or `control`.
    pub fn name(self) -> &'static str {
        match self {
            Probe::Form(form) => form.name(),
            Probe::Control => "control",
        }
    }
}

/// The exact text `probe` writes for the upstream target `upstream#number` whose web URL is
/// `url`, the link-text form linking to the fork's web URL `fork_url`.
pub fn probe_text(probe: Probe, upstream: &str, number: u64, url: &str, fork_url: &str) -> String {
    let reference = format!("{upstream}#{number}");
    match probe {
        Probe::Form(Form::Plain) => format!("`{reference}`"),
        Probe::Form(Form::Url) => format!("`{url}`"),
        Probe::Form(Form::LinkText) => format!("[`{reference}`]({fork_url})"),
        Probe::Form(Form::TaskList) => format!("- [ ] `{reference}`"),
        Probe::Control => reference,
    }
}

/// A body holding `text` on its own line, after a neutral line.
fn body_with(text: &str) -> String {
    format!("Written by an xref-verify run.\n\n{text}\n")
}

/// The token, read only from [`TOKEN_VARIABLE`] through `lookup`.
pub fn token(lookup: &dyn Fn(&str) -> Option<String>) -> Result<String, String> {
    match lookup(TOKEN_VARIABLE) {
        Some(token) if !token.trim().is_empty() => Ok(token),
        _ => Err(format!("{TOKEN_VARIABLE} is not set")),
    }
}

/// Whether the run's reading can clear surfaces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Every surface's control was linked.
    Conclusive,
    /// At least one surface's control was not linked.
    Inconclusive,
}

impl Verdict {
    /// The verdict's name in the report.
    pub fn name(self) -> &'static str {
        match self {
            Verdict::Conclusive => "conclusive",
            Verdict::Inconclusive => "inconclusive",
        }
    }
}

/// An upstream target issue and whether its timeline shows it linked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub number: u64,
    pub url: String,
    pub linked: bool,
}

/// One surface's targets: one per form, then the control's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SurfaceTargets {
    pub surface: Surface,
    pub targets: Vec<(Probe, Target)>,
}

impl SurfaceTargets {
    /// The target of `probe` on this surface.
    fn target(&self, probe: Probe) -> &Target {
        self.targets
            .iter()
            .find(|(p, _)| *p == probe)
            .map(|(_, target)| target)
            .expect("every surface holds a target for every probe, as `create_targets` builds it")
    }

    /// Whether this surface's control was linked.
    pub fn observed(&self) -> bool {
        self.target(Probe::Control).linked
    }
}

/// What the run created and cleanup undoes.
#[derive(Default, Debug)]
struct Ledger {
    upstream_issues: Vec<u64>,
    fork_issues: Vec<u64>,
    fork_pulls: Vec<u64>,
    fork_branches: Vec<String>,
}

/// What the fork's precondition read gives the run.
struct Fork {
    html_url: String,
    default_branch: String,
}

/// The fork is public, a fork of the upstream and has issues on; the upstream is public with
/// issues on. Nothing is written before both hold.
fn preconditions(client: &Client<'_>, options: &Options) -> Result<Fork, String> {
    let upstream = client.repository(&options.upstream)?;
    require(&options.upstream, "public", is_public(&upstream))?;
    require(
        &options.upstream,
        "issues on",
        flag(&upstream, "has_issues"),
    )?;
    let fork = client.repository(&options.fork)?;
    require(&options.fork, "public", is_public(&fork))?;
    require(&options.fork, "a fork", flag(&fork, "fork"))?;
    let parent = fork
        .get("parent")
        .and_then(|parent| parent.get("full_name"))
        .and_then(Value::as_str);
    require(
        &options.fork,
        &format!("a fork of {}", options.upstream),
        parent == Some(options.upstream.as_str()),
    )?;
    require(&options.fork, "issues on", flag(&fork, "has_issues"))?;
    let field = |key: &str| {
        fork.get(key)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| format!("{} has no {key}", options.fork))
    };
    Ok(Fork {
        html_url: field("html_url")?,
        default_branch: field("default_branch")?,
    })
}

fn is_public(repo: &Value) -> bool {
    repo.get("private") == Some(&Value::Bool(false))
}

fn flag(repo: &Value, key: &str) -> bool {
    repo.get(key) == Some(&Value::Bool(true))
}

fn require(name: &str, property: &str, holds: bool) -> Result<(), String> {
    if holds {
        Ok(())
    } else {
        Err(format!(
            "precondition: {name} is not {property}; nothing was written"
        ))
    }
}

/// Opens the 25 upstream targets.
fn create_targets(
    client: &Client<'_>,
    options: &Options,
    ledger: &mut Ledger,
) -> Result<Vec<SurfaceTargets>, String> {
    let mut surfaces = Vec::new();
    for surface in Surface::ALL {
        let mut targets = Vec::new();
        for probe in Probe::ALL {
            let title = format!(
                "xref-verify {} target: {} {}",
                options.run_tag,
                surface.name(),
                probe.name()
            );
            let created = client.create_issue(
                &options.upstream,
                &title,
                "A target issue of an xref-verify run; it tracks no work.",
            )?;
            ledger.upstream_issues.push(created.number);
            targets.push((
                probe,
                Target {
                    number: created.number,
                    url: created.html_url,
                    linked: false,
                },
            ));
        }
        surfaces.push(SurfaceTargets { surface, targets });
    }
    Ok(surfaces)
}

/// Writes every cell and control from the fork.
fn write_cells(
    client: &Client<'_>,
    options: &Options,
    fork: &Fork,
    surfaces: &[SurfaceTargets],
    ledger: &mut Ledger,
) -> Result<(), String> {
    let tag = &options.run_tag;
    let repo = &options.fork;
    let of = |surface: Surface| {
        surfaces
            .iter()
            .find(|s| s.surface == surface)
            .expect("every surface has its targets, as `create_targets` builds them")
    };
    let text = |surface: Surface, probe: Probe| {
        let target = of(surface).target(probe);
        probe_text(
            probe,
            &options.upstream,
            target.number,
            &target.url,
            &fork.html_url,
        )
    };

    for probe in Probe::ALL {
        let title = format!("xref-verify {tag} carrier: issue_body {}", probe.name());
        let created =
            client.create_issue(repo, &title, &body_with(&text(Surface::IssueBody, probe)))?;
        ledger.fork_issues.push(created.number);
    }

    let carrier = client.create_issue(
        repo,
        &format!("xref-verify {tag} carrier: comment"),
        "Carries the comments of an xref-verify run.",
    )?;
    ledger.fork_issues.push(carrier.number);
    for probe in Probe::ALL {
        client.comment(
            repo,
            carrier.number,
            &body_with(&text(Surface::Comment, probe)),
        )?;
    }

    let base = client.branch_head(repo, &fork.default_branch)?;
    let base_tree = client.commit_tree(repo, &base)?;
    for probe in Probe::ALL {
        let name = format!("pr-{}", probe.name());
        let tree = client.create_tree(
            repo,
            &base_tree,
            &format!("xref-verify/{tag}/{name}.txt"),
            &format!("xref-verify {tag} {name}\n"),
        )?;
        let commit = client.create_commit(
            repo,
            &format!(
                "xref-verify {tag} carrier: pull request head {}",
                probe.name()
            ),
            &tree,
            &base,
        )?;
        let branch = format!("xref-verify/{tag}/{name}");
        client.create_branch(repo, &branch, &commit)?;
        ledger.fork_branches.push(branch.clone());
        let pull = client.create_pull(
            repo,
            &text(Surface::PrTitle, probe),
            &body_with(&text(Surface::PrBody, probe)),
            &branch,
            &fork.default_branch,
        )?;
        ledger.fork_pulls.push(pull.number);
    }

    let mut parent = base;
    let mut parent_tree = base_tree;
    for probe in Probe::ALL {
        let name = format!("commit-{}", probe.name());
        let tree = client.create_tree(
            repo,
            &parent_tree,
            &format!("xref-verify/{tag}/{name}.txt"),
            &format!("xref-verify {tag} {name}\n"),
        )?;
        let message = format!(
            "xref-verify {tag} carrier: commit_message {}\n\n{}\n",
            probe.name(),
            text(Surface::CommitMessage, probe)
        );
        parent = client.create_commit(repo, &message, &tree, &parent)?;
        parent_tree = tree;
    }
    let branch = format!("xref-verify/{tag}/commits");
    client.create_branch(repo, &branch, &parent)?;
    ledger.fork_branches.push(branch);
    Ok(())
}

/// Whether a timeline shows its issue linked: a `cross-referenced` event, or a `referenced`
/// event with a commit.
pub fn linked(events: &[Value]) -> bool {
    events
        .iter()
        .any(|event| match event.get("event").and_then(Value::as_str) {
            Some("cross-referenced") => true,
            Some("referenced") => event.get("commit_id").is_some_and(|id| !id.is_null()),
            _ => false,
        })
}

/// Reads every unlinked target's timeline every [`POLL_INTERVAL`] until all are linked or the
/// deadline `wait` after the first read has passed.
fn poll(
    client: &Client<'_>,
    options: &Options,
    surfaces: &mut [SurfaceTargets],
) -> Result<(), String> {
    let clock = client.clock();
    let deadline = clock.now() + Duration::from_secs(options.wait);
    loop {
        for surface in surfaces.iter_mut() {
            for (_, target) in surface.targets.iter_mut().filter(|(_, t)| !t.linked) {
                target.linked = linked(&client.timeline(&options.upstream, target.number)?);
            }
        }
        let all = surfaces
            .iter()
            .all(|s| s.targets.iter().all(|(_, t)| t.linked));
        let now = clock.now();
        if all || now >= deadline {
            return Ok(());
        }
        clock.sleep(POLL_INTERVAL.min(deadline - now));
    }
}

/// Closes every created pull request and issue and deletes every created branch, returning
/// what failed.
fn cleanup(client: &Client<'_>, options: &Options, ledger: &Ledger) -> Vec<String> {
    let mut failures = Vec::new();
    let mut note = |result: Result<(), String>| {
        if let Err(error) = result {
            failures.push(error);
        }
    };
    for &number in &ledger.fork_pulls {
        note(client.close_pull(&options.fork, number));
    }
    for branch in &ledger.fork_branches {
        note(client.delete_branch(&options.fork, branch));
    }
    for &number in &ledger.fork_issues {
        note(client.close_issue(&options.fork, number));
    }
    for &number in &ledger.upstream_issues {
        note(client.close_issue(&options.upstream, number));
    }
    failures
}

/// The run's outcome, as the report states it.
#[derive(Debug, PartialEq, Eq)]
pub struct Report {
    pub upstream: String,
    pub fork: String,
    pub run_tag: String,
    pub surfaces: Vec<SurfaceTargets>,
    pub cleanup_failures: Vec<String>,
}

impl Report {
    /// Conclusive when every surface is observed.
    pub fn verdict(&self) -> Verdict {
        if self.surfaces.iter().all(SurfaceTargets::observed) {
            Verdict::Conclusive
        } else {
            Verdict::Inconclusive
        }
    }

    /// The JSON report, keys in their stated order.
    pub fn json(&self) -> String {
        let string = |s: &str| Value::String(s.to_owned()).to_string();
        let result = |t: &Target| string(if t.linked { "linked" } else { "not_linked" });
        let mut out = String::from("{\n");
        for (key, value) in [
            ("upstream", &self.upstream),
            ("fork", &self.fork),
            ("run_tag", &self.run_tag),
        ] {
            let _ = writeln!(out, "  \"{key}\": {},", string(value));
        }
        let _ = writeln!(out, "  \"verdict\": {},", string(self.verdict().name()));
        out.push_str("  \"surfaces\": [\n");
        for (i, surface) in self.surfaces.iter().enumerate() {
            let control = surface.target(Probe::Control);
            let cells: Vec<String> = Form::ALL
                .iter()
                .map(|&form| {
                    let target = surface.target(Probe::Form(form));
                    format!(
                        "{{\"form\": {}, \"target\": {}, \"result\": {}}}",
                        string(form.name()),
                        target.number,
                        result(target)
                    )
                })
                .collect();
            let _ = write!(
                out,
                "    {{\"surface\": {}, \"observed\": {}, \"control\": {{\"target\": {}, \
                 \"result\": {}}}, \"cells\": [{}]}}",
                string(surface.surface.name()),
                surface.observed(),
                control.number,
                result(control),
                cells.join(", ")
            );
            out.push_str(if i + 1 < self.surfaces.len() {
                ",\n"
            } else {
                "\n"
            });
        }
        out.push_str("  ],\n");
        let failures: Vec<String> = self.cleanup_failures.iter().map(|f| string(f)).collect();
        let _ = writeln!(out, "  \"cleanup_failures\": [{}]", failures.join(", "));
        out.push_str("}\n");
        out
    }

    /// The markdown table and verdict appended to the job summary.
    pub fn summary(&self) -> String {
        let cell = |t: &Target| if t.linked { "linked" } else { "not linked" };
        let mut out = format!(
            "## xref-verify {}\n\nUpstream `{}`, fork `{}`.\n\n| Surface |",
            self.run_tag, self.upstream, self.fork
        );
        for form in Form::ALL {
            let _ = write!(out, " {} |", form.name());
        }
        out.push_str(" control | observed |\n| --- |");
        out.push_str(&" --- |".repeat(Form::ALL.len() + 2));
        out.push('\n');
        for surface in &self.surfaces {
            let _ = write!(out, "| {} |", surface.surface.name());
            for form in Form::ALL {
                let _ = write!(out, " {} |", cell(surface.target(Probe::Form(form))));
            }
            let _ = writeln!(
                out,
                " {} | {} |",
                cell(surface.target(Probe::Control)),
                if surface.observed() { "yes" } else { "no" }
            );
        }
        let _ = writeln!(out, "\nVerdict: **{}**.", self.verdict().name());
        if !self.cleanup_failures.is_empty() {
            out.push_str("\nCleanup failures:\n\n");
            for failure in &self.cleanup_failures {
                let _ = writeln!(out, "- {failure}");
            }
        }
        out
    }
}

/// Writes the JSON report, creating its directory, and appends the summary.
fn write_report(options: &Options, report: &Report) -> Result<(), String> {
    if let Some(dir) = options.report.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }
    std::fs::write(&options.report, report.json())
        .map_err(|e| format!("cannot write {}: {e}", options.report.display()))?;
    append(&options.summary, &report.summary())
}

fn append(path: &Path, text: &str) -> Result<(), String> {
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut file| file.write_all(text.as_bytes()))
        .map_err(|e| format!("cannot append to {}: {e}", path.display()))
}

/// Runs the check: preconditions, writes, the poll, cleanup and the report.
pub fn run(
    options: &Options,
    transport: &dyn Transport,
    clock: &dyn Clock,
) -> Result<Verdict, String> {
    let client = Client::new(transport, clock);
    let fork = preconditions(&client, options)?;
    let mut ledger = Ledger::default();
    let outcome = create_targets(&client, options, &mut ledger).and_then(|mut surfaces| {
        write_cells(&client, options, &fork, &surfaces, &mut ledger)?;
        poll(&client, options, &mut surfaces)?;
        Ok(surfaces)
    });
    let cleanup_failures = cleanup(&client, options, &ledger);
    for failure in &cleanup_failures {
        eprintln!("cleanup failed: {failure}");
    }
    let report = Report {
        upstream: options.upstream.clone(),
        fork: options.fork.clone(),
        run_tag: options.run_tag.clone(),
        surfaces: outcome?,
        cleanup_failures,
    };
    write_report(options, &report)?;
    Ok(report.verdict())
}

#[cfg(test)]
mod tests;
