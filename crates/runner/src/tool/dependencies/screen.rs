//! `mintswarm-runner tool screen`: screens the packages a plan declares, for the plan approval
//! (`plan`), and the packages a lockfile change brings in, for the review stage's dependency
//! verdict (`review`), the port of `dependencies/screen.py`.
//!
//! ```text
//! mintswarm-runner tool screen plan --plan PATH --root DIR --out FILE
//! mintswarm-runner tool screen review --dir DIR
//! mintswarm-runner tool screen packages --record FILE
//! ```
//!
//! The arguments after `plan`, `review` or `packages` follow [`plan_args`]: each flag once, as
//! `--flag value`. Any other first word is refused with the usage of every form. Every request goes
//! through the [`Transport`] it is given, which the binary builds by [`live_transport`]: over
//! `crates.io`, `index.crates.io`, `registry.npmjs.org` and `api.osv.dev` for `plan`, and over
//! `api.osv.dev` alone for `review`, which makes no registry request. The typosquat list is the
//! one the binary embeds, given as [`PopularNames`]. The tool runs no program. Both modes write
//! version 1 of the dependency-screen record, as Python's `json.dumps(indent=2,
//! sort_keys=True)` lays it out, and list `advisory`, `yanked`, `deprecated` and `typosquat` as
//! the only disqualifiers. Errors go to stderr as `screen: <message>`.
//!
//! ## plan
//!
//! It reads the `new_dependencies` of the plan's frontmatter `footprint` in-process, through the
//! plan floor's footprint reader, and screens every declared package at the version the plan
//! would bring in: what `cargo add` picks (the newest non-yanked, non-prerelease version on
//! crates.io, or the newest non-prerelease one when all are yanked) or what `pnpm add` picks
//! (npm's `dist-tags.latest`). A `Cargo.toml` manifest means crates.io, a `package.json`
//! manifest npm; any other manifest, or one that is not a plain relative path, is `unscreened`.
//!
//! Each record holds `name`, `manifest`, `ecosystem`, `version`, `status`, `reason`,
//! `disqualifiers`, `size` (`download_bytes`, `unpacked_bytes`, `file_count`), `dependencies`,
//! `author` (the publisher, owners, the publisher's first release, the previous publisher and
//! `publisher_changed`), `establishment` (creation date and `age_days`, releases, downloads,
//! repository and last release) and `problems` (`advisories`, `yanked`, `deprecated`,
//! `typosquat_of`). `dependencies` gives `direct`, the non-dev, non-optional dependencies of the
//! version, and `transitive`, the packages a bounded walk of the registry dependency data finds
//! (depth 3, at most 40 requests, each dependency at its newest version) that are not already in
//! the `Cargo.lock` or `pnpm-lock.yaml` nearest above the manifest, which is parsed in-process,
//! with `lockfile` naming it. `approximate` is set when a cap, a failed request or a name it
//! cannot ask about cut the walk short, or when the lockfile cannot be read. A package that
//! cannot be screened in full is `unscreened` with its reason, never `screened`.
//!
//! It prints `N screened, M unscreened, K with disqualifiers: OUT`. Exits 0 whatever happens to
//! single packages, and 2 on bad arguments, a `--root` that is not a directory, an unreadable
//! plan, a frontmatter that is not usable or holds no footprint, a typosquat list that cannot be
//! used or a record that cannot be written.
//!
//! ## packages
//!
//! It reads a plan-mode record, as `plan` writes it, the way the plan floor's dependency-screen
//! rule reads it ([`parse_screen`]), and prints one JSON object on one line, for the plan
//! approval package's Package rows: `{"status": "usable", "packages": [...]}`, each package
//! object as the record holds it, or `{"status": "unusable-record", "reason": "..."}` for a
//! record that is not UTF-8, not strict JSON or not one the rule reads (another `tool`,
//! `version` or `mode`, a package without a string `name`, `manifest` or `reason`, a status
//! other than `screened` or `unscreened`, or disqualifiers that are not unique known values),
//! both exiting 0. A record that is missing or unreadable exits 2, as bad arguments do, so a
//! caller tells a failed run apart from a record the rule refuses. It makes no request and
//! writes nothing.
//!
//! ## review
//!
//! Run by the dispatching session after `tool prefetch`, on the same `--dir`. It first removes a
//! `DIR/screen.json` left by an earlier run: a symlink is unlinked, never followed. With no
//! `DIR/packages.json` it prints `no packages.json` and exits 0.
//!
//! Otherwise it checks `DIR/prefetch.json` against `packages.json`, entry by entry, and screens
//! every package, direct and transitive alike, at its locked version, from the registry metadata
//! prefetch left in `DIR/<ecosystem>/<name>@<version>/metadata.json` and one batched advisory
//! query.
//!
//! It writes `DIR/screen.json` with `mode: review`, the `date`, the `advisory_source` and one
//! record per `packages.json` entry: `name`, `ecosystem` (`cargo` as `crates.io`), `lockfile`,
//! `version`, `direct`, `status`, `reason`, `signals`, `problems`, `disqualifiers`, `flags` and
//! `flagged`.
//!
//! A package is `unscreened`, with its reason, when its prefetch status is not `fetched`, when
//! `prefetch.json` gives no usable directory for it, when its `metadata.json` is missing, a
//! symlink, unreadable, not JSON or without a `registry` object, or when its advisory query
//! fails, as a whole or for that package. An unscreened package is never clean: it carries the
//! `unscreened` flag.
//!
//! `flags` lists the disqualifiers, then, in this order, `new_package` (created under 90 days
//! ago), `new_version` (published under 14 days ago), `publisher_changed`, `low_downloads` (under
//! 10000, crates.io only), `no_repository` and `unscreened`; `flagged` is true when there is any.
//! An `"unavailable"` value never flags by itself.
//!
//! It prints `N screened, M unscreened, K flagged: DIR/screen.json`. Exits 0 whatever happens to
//! single packages, and 2 on bad arguments, a malformed `packages.json` or `prefetch.json`, a
//! stale output that cannot be removed, an output that cannot be written or a typosquat list that
//! cannot be used.

use std::ffi::OsString;
use std::io::Write;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use mintswarm_domain::records::Json;
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};
use mintswarm_rules::json::{Style, dumps};
use mintswarm_rules::plan_floor::rules::parse_screen;

use self::plan::{PlanArgs, plan};
use self::review::{Reviewed, review};
use super::prefetch::Shown;
use super::transport::{self, Host, Transport};
use super::typosquat::{NamesError, PopularNames};
use crate::tool::plan_args::{self, Spec};

mod plan;
mod record;
mod registry;
mod review;

/// The usage line of the plan mode, given with its argument refusals.
pub const PLAN_USAGE: &str =
    "usage: mintswarm-runner tool screen plan --plan PATH --root DIR --out FILE";

/// The usage line of the review mode, given with its argument refusals.
pub const REVIEW_USAGE: &str = "usage: mintswarm-runner tool screen review --dir DIR";

/// The usage line of the packages mode, given with its argument refusals.
pub const PACKAGES_USAGE: &str = "usage: mintswarm-runner tool screen packages --record FILE";

const PLAN_SPEC: Spec = Spec {
    required: &["--plan", "--root", "--out"],
    optional: &[],
    usage: PLAN_USAGE,
    issue: false,
};

const REVIEW_SPEC: Spec = Spec {
    required: &["--dir"],
    optional: &[],
    usage: REVIEW_USAGE,
    issue: false,
};

const PACKAGES_SPEC: Spec = Spec {
    required: &["--record"],
    optional: &[],
    usage: PACKAGES_USAGE,
    issue: false,
};

/// The user agent of every request.
const USER_AGENT: &str = "mintswarm-dependency-screen";

/// The seconds of a day.
const DAY: u64 = 24 * 60 * 60;

/// Today in UTC, as days since 1970-01-01.
pub fn today() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs() / DAY)
}

/// The live transport of the mode `argv` names, `argv` being the arguments after `screen`:
/// narrowed to `crates.io`, `index.crates.io`, `registry.npmjs.org` and `api.osv.dev` for
/// `plan`, and to `api.osv.dev` for anything else; `packages` never uses it. When it cannot be built, a transport whose
/// every request fails with that setup error, so every package asked about is recorded
/// unscreened.
pub fn live_transport(argv: &[OsString]) -> Box<dyn Transport> {
    if argv
        .first()
        .is_some_and(|command| command.as_os_str() == "plan")
    {
        transport::live(
            &[Host::Crates, Host::IndexCrates, Host::Npm, Host::Osv],
            USER_AGENT,
        )
    } else {
        transport::live(&[Host::Osv], USER_AGENT)
    }
}

/// The usage of every form, given when the mode is missing or unknown.
fn usage() -> Unusable {
    Unusable::new(format!("{PLAN_USAGE}; {REVIEW_USAGE}; {PACKAGES_USAGE}"))
}

/// The plan-mode screen record at `path` as one JSON object on one line: its `packages` when the
/// plan floor reads it, else the `unusable-record` status and the reason; an unreadable file is
/// the error.
fn packages(path: &Path, shown: &str) -> Result<String, Unusable> {
    let bytes = std::fs::read(path).map_err(|error| Unusable::new(format!("{shown}: {error}")))?;
    let status = |name: &str, key: &str, value: Json| {
        let object = vec![
            ("status".to_owned(), Json::String(name.to_owned())),
            (key.to_owned(), value),
        ];
        dumps(&Json::Object(object), Style::LINE)
    };
    let refused = |why: &str| status("unusable-record", "reason", Json::String(why.to_owned()));
    let Ok(text) = String::from_utf8(bytes) else {
        return Ok(refused("it is not UTF-8"));
    };
    let Ok(record) = mintswarm_rules::json::read(&text) else {
        return Ok(refused("the screen record is not strict JSON"));
    };
    let packages = match parse_screen(&record) {
        Ok(packages) => packages,
        Err(why) => return Ok(refused(why)),
    };
    let objects = packages
        .iter()
        .map(|package| Json::Object(package.fields.to_vec()))
        .collect();
    Ok(status("usable", "packages", Json::Array(objects)))
}

/// Run the tool with `argv`, the arguments after `screen`, in `cwd`, asking the registries and
/// OSV through `transport`, with `names` as the typosquat list and `today` as days since the epoch.
pub fn run(
    argv: &[OsString],
    cwd: &Path,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
    transport: &dyn Transport,
    names: Result<&PopularNames, NamesError>,
    today: u64,
) -> Outcome {
    match execute(argv, cwd, transport, names, today) {
        Ok(line) => {
            let _ = writeln!(stdout, "{line}");
            let _ = stdout.flush();
            Ok(Verdict::Clean)
        }
        Err(unusable) => {
            let _ = writeln!(stderr, "screen: {unusable}");
            Err(unusable)
        }
    }
}

/// Screens the packages of the mode `argv` names; the line to print.
fn execute(
    argv: &[OsString],
    cwd: &Path,
    transport: &dyn Transport,
    names: Result<&PopularNames, NamesError>,
    today: u64,
) -> Result<String, Unusable> {
    let Some((command, rest)) = argv.split_first() else {
        return Err(usage());
    };
    if command.as_os_str() == "plan" {
        let args = plan_args::parse(rest, &PLAN_SPEC)?;
        let given = PlanArgs {
            plan: args.required("--plan"),
            root: args.required("--root"),
            out: args.required("--out"),
        };
        return plan(&given, cwd, transport, names, today);
    }
    if command.as_os_str() == "packages" {
        let args = plan_args::parse(rest, &PACKAGES_SPEC)?;
        let given = args.required("--record");
        return packages(&cwd.join(given), given);
    }
    if command.as_os_str() != "review" {
        return Err(usage());
    }
    let args = plan_args::parse(rest, &REVIEW_SPEC)?;
    let names = names.map_err(|error| Unusable::new(error.to_string()))?;
    let given = args.required("--dir");
    let shown = Shown::new(given);
    match review(&cwd.join(given), &shown, transport, names, today)? {
        Reviewed::NoPackages => Ok("no packages.json".to_owned()),
        Reviewed::Written {
            screened,
            unscreened,
            flagged,
        } => Ok(format!(
            "{screened} screened, {unscreened} unscreened, {flagged} flagged: {}/screen.json",
            shown.dir()
        )),
    }
}

#[cfg(test)]
mod tests;
