//! The arguments of `msw-tracker`, design #848 §11: parsing argv into a [`Request`].
//!
//! - `search QUERY [--state open|closed|all] [--type T]... [--tracker KEY] [--limit N]`: exactly
//!   one query; the state defaults to `all` and the limit to 10, within `1..=50`; `--type` may
//!   repeat, and takes the corpus's type names.
//! - `view N [--tracker KEY]`: N a positive integer.
//!
//! A flag takes its value as the next argument or after `=`. Anything else, a repeated
//! single-valued flag, an unknown flag or type, or an argument that is not UTF-8, is a usage
//! error, exit 2.

use mintswarm_domain::corpus::ItemType;
use mintswarm_domain::ids::{IssueNumber, TrackerKey};

use super::Fail;
use crate::corpus::lexical::{Filters, StateFilter};
use crate::corpus::search::{DEFAULT_LIMIT, MAX_LIMIT};

/// The usage line, the message of a usage error.
pub const USAGE: &str = "usage: msw-tracker search QUERY [--state open|closed|all] [--type T]... \
[--tracker KEY] [--limit N] | msw-tracker view N [--tracker KEY]";

/// A parsed call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// `search`.
    Search {
        /// The query, as given.
        query: String,
        /// The filters.
        filters: Filters,
        /// The most rows to print.
        limit: usize,
    },
    /// `view`.
    View {
        /// The item's number.
        number: IssueNumber,
        /// The tracker given, `None` for the corpus's one tracking tracker.
        tracker: Option<TrackerKey>,
    },
}

impl Request {
    /// Whether the call is a `view`.
    pub fn is_view(&self) -> bool {
        matches!(self, Request::View { .. })
    }
}

/// A flag of `argv` and its value, or a positional argument.
enum Arg<'a> {
    Flag(&'a str, &'a str),
    Positional(&'a str),
}

/// The arguments after the command, read as flags with values and positional arguments.
fn args<'a>(argv: &[&'a str]) -> Result<Vec<Arg<'a>>, Fail> {
    let mut out = Vec::new();
    let mut rest = argv.iter().copied();
    while let Some(arg) = rest.next() {
        if let Some(flag) = arg.strip_prefix("--") {
            match flag.split_once('=') {
                Some((name, value)) => out.push(Arg::Flag(name, value)),
                None => out.push(Arg::Flag(flag, rest.next().ok_or_else(Fail::usage)?)),
            }
        } else {
            out.push(Arg::Positional(arg));
        }
    }
    Ok(out)
}

/// A tracker key given to `--tracker`.
fn tracker(value: &str) -> Result<TrackerKey, Fail> {
    TrackerKey::new(value).map_err(|_| Fail::usage())
}

/// A positive integer written in ASCII digits.
fn positive(text: &str) -> Option<u64> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse().ok().filter(|value| *value != 0)
}

/// Set `slot` to `value` once; a second time is a usage error.
fn once<T>(slot: &mut Option<T>, value: T) -> Result<(), Fail> {
    if slot.is_some() {
        return Err(Fail::usage());
    }
    *slot = Some(value);
    Ok(())
}

/// `argv`, the arguments after `msw-tracker`, as a request.
pub fn parse(argv: &[Vec<u8>]) -> Result<Request, Fail> {
    let argv: Vec<&str> = argv
        .iter()
        .map(|arg| std::str::from_utf8(arg).map_err(|_| Fail::usage()))
        .collect::<Result<_, _>>()?;
    match argv.split_first() {
        Some((&"search", rest)) => search(rest),
        Some((&"view", rest)) => view(rest),
        _ => Err(Fail::usage()),
    }
}

fn search(argv: &[&str]) -> Result<Request, Fail> {
    let (mut query, mut state, mut tracker_key, mut limit) = (None, None, None, None);
    let mut types = Vec::new();
    for arg in args(argv)? {
        match arg {
            Arg::Positional(text) => once(&mut query, text.to_owned())?,
            Arg::Flag("state", value) => {
                let filter = match value {
                    "open" => StateFilter::Open,
                    "closed" => StateFilter::Closed,
                    "all" => StateFilter::All,
                    _ => return Err(Fail::usage()),
                };
                once(&mut state, filter)?;
            }
            Arg::Flag("type", value) => {
                let item_type = ItemType::ALL
                    .iter()
                    .copied()
                    .find(|known| known.as_str() == value)
                    .ok_or_else(Fail::usage)?;
                if !types.contains(&item_type) {
                    types.push(item_type);
                }
            }
            Arg::Flag("tracker", value) => once(&mut tracker_key, tracker(value)?)?,
            Arg::Flag("limit", value) => {
                let value = positive(value)
                    .and_then(|value| usize::try_from(value).ok())
                    .filter(|value| *value <= MAX_LIMIT)
                    .ok_or_else(Fail::usage)?;
                once(&mut limit, value)?;
            }
            Arg::Flag(..) => return Err(Fail::usage()),
        }
    }
    Ok(Request::Search {
        query: query.ok_or_else(Fail::usage)?,
        filters: Filters {
            state: state.unwrap_or_default(),
            types,
            tracker: tracker_key,
        },
        limit: limit.unwrap_or(DEFAULT_LIMIT),
    })
}

fn view(argv: &[&str]) -> Result<Request, Fail> {
    let (mut number, mut tracker_key) = (None, None);
    for arg in args(argv)? {
        match arg {
            Arg::Positional(text) => {
                once(
                    &mut number,
                    IssueNumber(positive(text).ok_or_else(Fail::usage)?),
                )?;
            }
            Arg::Flag("tracker", value) => once(&mut tracker_key, tracker(value)?)?,
            Arg::Flag(..) => return Err(Fail::usage()),
        }
    }
    Ok(Request::View {
        number: number.ok_or_else(Fail::usage)?,
        tracker: tracker_key,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(args: &[&str]) -> Result<Request, Fail> {
        let argv: Vec<Vec<u8>> = args.iter().map(|arg| arg.as_bytes().to_vec()).collect();
        parse(&argv)
    }

    #[test]
    fn search_takes_its_defaults_and_flags() {
        assert_eq!(
            parsed(&["search", "flaky gates"]).unwrap(),
            Request::Search {
                query: "flaky gates".to_owned(),
                filters: Filters::default(),
                limit: DEFAULT_LIMIT,
            }
        );
        assert_eq!(
            parsed(&[
                "search",
                "--state=open",
                "--type",
                "plan",
                "--type",
                "pr",
                "q",
                "--tracker",
                "widgets",
                "--limit",
                "50",
            ])
            .unwrap(),
            Request::Search {
                query: "q".to_owned(),
                filters: Filters {
                    state: StateFilter::Open,
                    types: vec![ItemType::Plan, ItemType::PullRequest],
                    tracker: Some(TrackerKey::new("widgets").unwrap()),
                },
                limit: 50,
            }
        );
    }

    #[test]
    fn view_takes_a_number_and_a_tracker() {
        assert_eq!(
            parsed(&["view", "12", "--tracker", "widgets"]).unwrap(),
            Request::View {
                number: IssueNumber(12),
                tracker: Some(TrackerKey::new("widgets").unwrap()),
            }
        );
    }

    #[test]
    fn usage_errors_exit_2() {
        for args in [
            &[][..],
            &["find", "q"],
            &["search"],
            &["search", "a", "b"],
            &["search", "q", "--limit", "0"],
            &["search", "q", "--limit", "51"],
            &["search", "q", "--limit", "-1"],
            &["search", "q", "--state", "merged"],
            &["search", "q", "--state", "open", "--state", "all"],
            &["search", "q", "--type", "task"],
            &["search", "q", "--tracker", "a", "--tracker", "b"],
            &["search", "q", "--tracker", "a/b"],
            &["search", "q", "--unknown", "x"],
            &["search", "q", "--limit"],
            &["view"],
            &["view", "0"],
            &["view", "+1"],
            &["view", "1", "2"],
            &["view", "1", "--state", "open"],
        ] {
            let fail = parsed(args).unwrap_err();
            assert_eq!(fail.exit, 2, "{args:?}");
        }
        let fail = parse(&[b"view".to_vec(), vec![0xff]]).unwrap_err();
        assert_eq!(fail.exit, 2);
    }
}
