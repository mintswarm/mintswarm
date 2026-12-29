#![cfg(test)]
//! What the item and pull request reads offer of their actions, against the stub: an
//! `open_on_github` action keeps its URL and reason and the read makes no write, `hidden`
//! actions are left out, and a `link_broken` reason adds one prompt to link GitHub again. A
//! refused write's error line names its reason and fallback URL. The checks read the exit code,
//! the class and the CLI's own lines only, never the plane's text.

mod stub;

use std::process::Output;

use mintswarm_proto::auth::v1::{
    ActionAvailability, ActionKind, AvailabilityReason, AvailabilityState,
};
use mintswarm_proto::control::v1::{
    Item, ListItemsResponse, ListPullsResponse, Pull, SubmitTicketRequest,
};
use prost::Name;
use prost_reflect::DynamicMessage;
use stub::{Home, REFUSED_DRAFT, REFUSED_URL, SESSION_TOKEN, Stub};

/// The fallback URL of the `open_on_github` action.
const OPEN_URL: &str = "https://github.com/acme/widgets/pull/7/files";

/// The prompt a `link_broken` read adds on stderr.
const PROMPT: &str = "mintswarm: the GitHub link is broken (refresh failed or revoked), so run \
                      mintswarm link to link GitHub again";

/// What a person runs to link GitHub again.
const LINK_AGAIN: &str = "run mintswarm link to link GitHub again";

/// One action's availability.
fn entry(
    action: ActionKind,
    state: AvailabilityState,
    reason: AvailabilityReason,
    url: &str,
) -> ActionAvailability {
    ActionAvailability {
        action: action as i32,
        state: state as i32,
        url: url.to_owned(),
        reason: reason as i32,
    }
}

/// `comment` act, `review` open on GitHub for `reason`, and `merge` hidden.
fn mixed(reason: AvailabilityReason) -> Vec<ActionAvailability> {
    vec![
        entry(
            ActionKind::Comment,
            AvailabilityState::Act,
            AvailabilityReason::Unspecified,
            "",
        ),
        entry(
            ActionKind::Review,
            AvailabilityState::OpenOnGithub,
            reason,
            OPEN_URL,
        ),
        entry(
            ActionKind::Merge,
            AvailabilityState::Hidden,
            AvailabilityReason::NonInteractiveSession,
            "",
        ),
    ]
}

/// A home whose config points at `stub`, with the project `widgets` and a stored session.
fn home_for(stub: &Stub) -> Home {
    let home = signed_out(stub);
    home.store_token(&stub.origin(), SESSION_TOKEN);
    home
}

/// A home whose config points at `stub`, with the project `widgets` and no stored session.
fn signed_out(stub: &Stub) -> Home {
    let home = Home::new();
    home.write_default(&format!(
        "address = \"{}\"\nproject = \"widgets\"\n",
        stub.address()
    ));
    home
}

/// `output`'s stdout as the ProtoJSON of `M`, after asserting that `output` succeeded.
fn printed<M>(output: &Output) -> M
where
    M: prost::Message + Name + Default,
{
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let pool = mintswarm_proto::descriptor_pool().expect("the descriptor pool decodes");
    let descriptor = pool
        .get_message_by_name(&M::full_name())
        .expect("the answer has a descriptor");
    let mut json = serde_json::Deserializer::from_slice(&output.stdout);
    let dynamic = DynamicMessage::deserialize(descriptor, &mut json).expect("stdout is ProtoJSON");
    dynamic.transcode_to().expect("stdout is the answer")
}

/// A read command, its RPC, and the availability of each record it printed.
struct Read {
    args: &'static [&'static str],
    rpc: &'static str,
    printed: fn(&Output) -> Vec<Vec<ActionAvailability>>,
}

/// The four reads that carry availability.
const READS: [Read; 4] = [
    Read {
        args: &["items", "list"],
        rpc: "ListItems",
        printed: |output| {
            printed::<ListItemsResponse>(output)
                .items
                .into_iter()
                .map(|item| item.availability)
                .collect()
        },
    },
    Read {
        args: &["items", "get", "42"],
        rpc: "GetItem",
        printed: |output| vec![printed::<Item>(output).availability],
    },
    Read {
        args: &["pulls", "list"],
        rpc: "ListPulls",
        printed: |output| {
            printed::<ListPullsResponse>(output)
                .pulls
                .into_iter()
                .map(|pull| pull.availability)
                .collect()
        },
    },
    Read {
        args: &["pulls", "get", "acme/widgets", "7"],
        rpc: "GetPull",
        printed: |output| vec![printed::<Pull>(output).availability],
    },
];

/// The stderr lines of `output` that say to link GitHub again.
fn prompts(output: &Output) -> Vec<String> {
    String::from_utf8_lossy(&output.stderr)
        .lines()
        .filter(|line| line.contains(LINK_AGAIN))
        .map(str::to_owned)
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn open_on_github_prints_its_url_and_reason_and_no_write() {
    for read in READS {
        let stub = Stub::start().await;
        stub.set_availability(mixed(AvailabilityReason::LinkBroken));
        let home = home_for(&stub);
        let output = home.run(read.args).await;
        let records = (read.printed)(&output);
        assert!(!records.is_empty(), "{:?}", read.args);
        for record in records {
            let open: Vec<_> = record
                .iter()
                .filter(|entry| entry.state == AvailabilityState::OpenOnGithub as i32)
                .collect();
            assert_eq!(open.len(), 1, "{:?}", read.args);
            assert_eq!(open[0].url, OPEN_URL);
            assert_eq!(open[0].reason, AvailabilityReason::LinkBroken as i32);
        }
        assert_eq!(stub.rpcs(), ["GetSession", read.rpc], "{:?}", read.args);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn hidden_actions_are_not_offered() {
    for read in READS {
        let stub = Stub::start().await;
        stub.set_availability(mixed(AvailabilityReason::InsufficientRole));
        let home = home_for(&stub);
        let output = home.run(read.args).await;
        for record in (read.printed)(&output) {
            assert!(
                record
                    .iter()
                    .all(|entry| entry.state != AvailabilityState::Hidden as i32),
                "{:?}: {record:?}",
                read.args
            );
            assert!(
                record
                    .iter()
                    .any(|entry| entry.action == ActionKind::Comment as i32
                        && entry.state == AvailabilityState::Act as i32),
                "{:?}: {record:?}",
                read.args
            );
            assert_eq!(record.len(), 2, "{:?}", read.args);
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn link_broken_prompts_to_link_again() {
    for read in READS {
        let stub = Stub::start().await;
        let mut entries = mixed(AvailabilityReason::LinkBroken);
        entries.push(entry(
            ActionKind::AddLabel,
            AvailabilityState::OpenOnGithub,
            AvailabilityReason::LinkBroken,
            OPEN_URL,
        ));
        stub.set_availability(entries);
        let home = home_for(&stub);
        let output = home.run(read.args).await;
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        assert_eq!(prompts(&output), [PROMPT], "{:?}", read.args);

        let stub = Stub::start().await;
        stub.set_availability(mixed(AvailabilityReason::InsufficientRole));
        let home = home_for(&stub);
        let output = home.run(read.args).await;
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        assert!(prompts(&output).is_empty(), "{:?}", read.args);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_write_names_its_reason_and_fallback_url() {
    let stub = Stub::start().await;
    let home = signed_out(&stub);
    let name = format!("projects/widgets/ticketDrafts/d{REFUSED_DRAFT}");
    let output = home.run(&["tickets", "submit", &name, "--etag", "e"]).await;
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(stub::class(&output), "PERMISSION_DENIED ACTION_REFUSED");
    assert!(output.stdout.is_empty());
    let request: SubmitTicketRequest = stub.single("SubmitTicket");
    assert_eq!(request.name, name);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let line = stderr.lines().last().expect("stderr holds the error line");
    assert!(
        line.contains(&format!("reason link_broken, fallback URL {REFUSED_URL}")),
        "{line}"
    );
    assert!(line.contains(LINK_AGAIN), "{line}");
    let (_, ids) = line
        .rsplit_once(" [session ")
        .expect("the line ends with the ids");
    assert!(ids.contains(" request_id ") && ids.ends_with(']'), "{line}");
}
