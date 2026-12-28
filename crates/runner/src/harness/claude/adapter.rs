//! The Claude Code adapter, [`ClaudeAdapter`].
//!
//! - **Availability** is read from the `harness.claude` probe result alone, and never by running
//!   the CLI: no result, an `unknown` result and a `logged_in: false` fact make the harness
//!   unavailable. A known result is available with its version, validated when `versions.toml`
//!   pins it, and its login facts when the probe told them.
//! - **The corrective turn** resumes the first turn's session: the first launch with the pinned
//!   resume flag and the session id before the prompt, and the message as the prompt.
//! - **The interrupt** is the pinned signal, sent to the process id the caller gives.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io;

use mintswarm_proto::runner::v1::probe_result;
use rustix::process::{Pid, Signal};

use super::launch::{self, StageLaunch};
use super::pins::Pins;
use super::stream::ClaudeReader;
use crate::harness::adapter::{
    Availability, HarnessAdapter, Launch, LaunchError, StreamReader, Unavailable,
};
use crate::probe::Capabilities;
use crate::probe::harness::{CREDENTIAL_MODE, LOGGED_IN};

/// The id of the harness probe's result.
pub const PROBE: &str = "harness.claude";

/// The Claude Code adapter, launching from a parent environment.
#[derive(Clone, Debug)]
pub struct ClaudeAdapter {
    environment: BTreeMap<OsString, OsString>,
}

impl ClaudeAdapter {
    /// An adapter whose launches start from `environment`, the parent's.
    pub fn new(environment: BTreeMap<OsString, OsString>) -> ClaudeAdapter {
        ClaudeAdapter { environment }
    }
}

impl HarnessAdapter for ClaudeAdapter {
    fn availability(&self, probes: &Capabilities) -> Availability {
        let unavailable = |reason| Availability::Unavailable { reason };
        let Some(result) = probes.result(PROBE) else {
            return unavailable(Unavailable::NoResult);
        };
        let Some(probe_result::Result::Known(known)) = &result.result else {
            return unavailable(Unavailable::Unknown);
        };
        let fact = |name: &str| known.facts.get(name).and_then(|fact| fact.value.as_ref());
        let logged_in = match fact(LOGGED_IN) {
            Some(probe_result::fact::Value::Flag(flag)) => Some(*flag),
            _ => None,
        };
        if logged_in == Some(false) {
            return unavailable(Unavailable::LoggedOut);
        }
        let credential_mode = match fact(CREDENTIAL_MODE) {
            Some(probe_result::fact::Value::Text(mode)) => Some(mode.clone()),
            _ => None,
        };
        Availability::Available {
            validated: known
                .version
                .as_deref()
                .is_some_and(|version| Pins::get().is_validated(version)),
            version: known.version.clone(),
            logged_in,
            credential_mode,
        }
    }

    fn launch(&self, stage: &StageLaunch) -> Result<Launch, LaunchError> {
        launch::build(&self.environment, stage)
    }

    fn correct(&self, first: &Launch, session: &str, message: &str) -> Launch {
        let mut args = first.args.clone();
        args.pop();
        let separated = args.last().is_some_and(|arg| arg == "--");
        if separated {
            args.pop();
        }
        args.extend(Pins::get().newest().resume.iter().map(OsString::from));
        args.push(OsString::from(session));
        if separated {
            args.push(OsString::from("--"));
        }
        args.push(OsString::from(message));
        Launch {
            args,
            ..first.clone()
        }
    }

    fn reader(&self) -> Box<dyn StreamReader> {
        Box::new(ClaudeReader::new())
    }

    fn interrupt_signal(&self) -> Signal {
        Pins::get().newest().interrupt
    }

    fn interrupt(&self, pid: Pid) -> io::Result<()> {
        rustix::process::kill_process(pid, self.interrupt_signal()).map_err(io::Error::from)
    }
}
