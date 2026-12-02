//! `mintswarm-runner tool screen review`: screens each package a lockfile change brings in, for
//! the review stage's dependency verdict, the port of `dependencies/screen.py review`.
//!
//! ```text
//! mintswarm-runner tool screen review --dir DIR
//! ```
//!
//! Run by the dispatching session after `tool prefetch`, on the same `--dir`. The arguments after
//! `review` follow [`plan_args`]: `--dir` once, as `--dir value`. Any other
//! first word, `plan` included, is refused with the usage. It first removes a `DIR/screen.json`
//! left by an earlier run: a symlink is unlinked, never followed. With no `DIR/packages.json` it
//! prints `no packages.json` and exits 0.
//!
//! Otherwise it checks `DIR/prefetch.json` against `packages.json`, entry by entry, and screens
//! every package, direct and transitive alike, at its locked version, from the registry metadata
//! prefetch left in `DIR/<ecosystem>/<name>@<version>/metadata.json` and one batched advisory
//! query. Every request goes through the [`Transport`] it is given, which the binary builds over
//! `api.osv.dev` alone ([`live_transport`]): review makes no registry request. The typosquat list
//! is the one the binary embeds, given as [`PopularNames`]. The tool runs no program.
//!
//! It writes `DIR/screen.json`, version 1 of the dependency-screen record, with `mode: review`,
//! the `date`, the `advisory_source` and one record per `packages.json` entry: `name`,
//! `ecosystem` (`cargo` as `crates.io`), `lockfile`, `version`, `direct`, `status`, `reason`,
//! `signals`, `problems`, `disqualifiers`, `flags` and `flagged`.
//!
//! A package is `unscreened`, with its reason, when its prefetch status is not `fetched`, when
//! `prefetch.json` gives no usable directory for it, when its `metadata.json` is missing, a
//! symlink, unreadable, not JSON or without a `registry` object, or when its advisory query
//! fails, as a whole or for that package. An unscreened package is never clean: it carries the
//! `unscreened` flag.
//!
//! `flags` lists the disqualifiers (`advisory`, `yanked`, `deprecated`, `typosquat`), then, in
//! this order, `new_package` (created under 90 days ago), `new_version` (published under 14 days
//! ago), `publisher_changed`, `low_downloads` (under 10000, crates.io only), `no_repository` and
//! `unscreened`; `flagged` is true when there is any. An `"unavailable"` value never flags by
//! itself.
//!
//! It prints `N screened, M unscreened, K flagged: DIR/screen.json`. Errors go to stderr as
//! `screen: <message>`. Exits 0 whatever happens to single packages, and 2 on bad arguments, a
//! malformed `packages.json` or `prefetch.json`, a stale output that cannot be removed, an output
//! that cannot be written or a typosquat list that cannot be used.

use std::ffi::OsString;
use std::io::Write;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use mintswarm_rules::exit::{Outcome, Unusable, Verdict};

use self::review::{Reviewed, review};
use super::prefetch::Shown;
use super::transport::{self, Host, Transport};
use super::typosquat::{NamesError, PopularNames};
use crate::tool::plan_args::{self, Spec};

mod record;
mod review;

/// The usage line, given with every argument refusal.
pub const USAGE: &str = "usage: mintswarm-runner tool screen review --dir DIR";

const SPEC: Spec = Spec {
    required: &["--dir"],
    optional: &[],
    usage: USAGE,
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

/// The live transport, narrowed to `api.osv.dev`. When it cannot be built, a transport whose
/// every request fails with that setup error, so every package queried is recorded unscreened.
pub fn live_transport() -> Box<dyn Transport> {
    transport::live(&[Host::Osv], USER_AGENT)
}

/// Run the tool with `argv`, the arguments after `screen`, in `cwd`, asking OSV through
/// `transport`, with `names` as the typosquat list and `today` as days since the epoch.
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

/// Screens the packages; the line to print.
fn execute(
    argv: &[OsString],
    cwd: &Path,
    transport: &dyn Transport,
    names: Result<&PopularNames, NamesError>,
    today: u64,
) -> Result<String, Unusable> {
    let Some((command, rest)) = argv.split_first() else {
        return Err(Unusable::new(USAGE));
    };
    if command.as_os_str() != "review" {
        return Err(Unusable::new(USAGE));
    }
    let args = plan_args::parse(rest, &SPEC)?;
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
