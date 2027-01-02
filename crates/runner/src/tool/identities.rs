//! `mintswarm-runner tool identities`: the bee's login, the keeper's login and the bee cut-over,
//! one per line, for the judged session skills, which compare Q&A record authors against them.
//!
//! The logins are `<slug>[bot]`, read from the App configs by
//! [`own_logins`](super::intake_trust::own_logins), the reader `tool ancestor-decisions` uses: the
//! first of `MSW_KEEPER_CONFIG` and `$HOME/.config/mintswarm/keeper-app.json` for the keeper, and
//! of `MSW_APP_CONFIG` and `$HOME/.config/mintswarm/bee-app.json` for the bee, each read through
//! `mintswarm_github`'s `AppConfig`, which needs every field of a real config. The cut-over is
//! [`BEE_CUTOVER`], the time from which a bee comment no longer counts as a decision.
//!
//! It takes no argument. It exits 0 with the three lines on stdout, and 2 with one
//! `identities: ` line on stderr for any argument or a config that does not read or has no usable
//! slug. The environment is read only through the closure the caller passes in; the tool makes
//! no request and writes nothing.

use std::ffi::OsString;
use std::io::Write;

use mintswarm_domain::corpus::BEE_CUTOVER;
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};

use super::intake_trust::own_logins;
use super::run_gates::Env;

/// The usage line.
pub const USAGE: &str = "usage: mintswarm-runner tool identities";

/// Runs the tool with `argv`, the arguments after `identities`, reading the environment through
/// `env`. Failures to write either stream are ignored.
pub fn run(
    argv: &[OsString],
    env: Env<'_>,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    let lines = if argv.is_empty() {
        own_logins(env).map(|[keeper, bee]| format!("{}\n{}\n{BEE_CUTOVER}\n", bee.0, keeper.0))
    } else {
        Err(USAGE.to_owned())
    };
    match lines {
        Ok(lines) => {
            let _ = write!(stdout, "{lines}");
            let _ = stdout.flush();
            Ok(Verdict::Clean)
        }
        Err(message) => {
            let unusable = Unusable::new(message);
            let _ = writeln!(stderr, "identities: {unusable}");
            Err(unusable)
        }
    }
}
