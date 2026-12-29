//! The [`TrustRule`] over a scripted source: the author list decides alone when it is not
//! empty, the trust permission decides when it is, `none` and an unknown role trust no one, and
//! the admitting role is the trusted setter's.

use mintswarm_config::{Eligibility, Trust, TrustPermission};
use mintswarm_domain::hosting::Host;
use mintswarm_domain::ids::{MappingName, ProjectId, TrackerKey};
use mintswarm_domain::project::{Tracker, TrackerRole};
use mintswarm_domain::tracker::{LabelSetter, LabelSetters, Login, RepoRole, SetBy};

use super::{Judgement, TrustRule};
use crate::testing::permissions::FakePermissions;
use crate::trust_permissions::TrackerRoles;

const LABEL: &str = "mintswarm";

fn login(name: &str) -> Login {
    Login(name.to_owned())
}

fn roles(source: &FakePermissions) -> TrackerRoles {
    TrackerRoles {
        source: source.shared(),
        project: ProjectId("widgets".to_owned()),
        tracker: Tracker {
            tracker_key: TrackerKey::new("issues").expect("a tracker key"),
            kind: Host::Github,
            locator: "acme/widgets".to_owned(),
            field_account: None,
            installation_id: None,
            role: TrackerRole::Tracking,
            mapping: MappingName::new("default").expect("a mapping name"),
            target: None,
        },
    }
}

fn rule_of(
    labels: &[&str],
    authors: &[&str],
    permission: TrustPermission,
    source: &FakePermissions,
) -> TrustRule {
    let trust = Trust {
        labels: labels.iter().map(|label| (*label).to_owned()).collect(),
        authors: authors.iter().map(|name| login(name)).collect(),
        own: vec![login("mintswarm-dev-keeper[bot]")],
    };
    TrustRule::new(trust, permission, Some(roles(source)))
}

fn rule(authors: &[&str], permission: TrustPermission, source: &FakePermissions) -> TrustRule {
    rule_of(&[LABEL], authors, permission, source)
}

fn setter(name: &str) -> SetBy {
    SetBy::Known(LabelSetter {
        login: login(name),
        bot: name.ends_with("[bot]"),
    })
}

fn set_by(name: &str) -> LabelSetters {
    let mut setters = LabelSetters::default();
    setters.insert(LABEL, setter(name));
    setters
}

async fn judge(rule: &TrustRule, name: &str) -> Judgement {
    rule.judge_now(&[LABEL.to_owned()], &set_by(name)).await
}

const UNTRUSTED: Judgement = Judgement {
    eligibility: Eligibility::Untrusted,
    admitted_by: None,
};

#[tokio::test]
async fn an_empty_author_list_with_write_trusts_a_writer_and_not_a_reader() {
    let source = FakePermissions::new()
        .with("writer", Some(RepoRole::Write))
        .with("reader", Some(RepoRole::Read));
    let rule = rule(&[], TrustPermission::Write, &source);
    assert!(rule.looks_up());
    assert_eq!(
        judge(&rule, "writer").await,
        Judgement {
            eligibility: Eligibility::Trusted,
            admitted_by: Some(RepoRole::Write),
        }
    );
    assert_eq!(judge(&rule, "reader").await, UNTRUSTED);
}

#[tokio::test]
async fn a_non_empty_author_list_ignores_an_unlisted_admin() {
    let source = FakePermissions::new().with("boss", Some(RepoRole::Admin));
    let rule = rule(&["zmij"], TrustPermission::Write, &source);
    assert!(!rule.looks_up());
    assert_eq!(judge(&rule, "boss").await, UNTRUSTED);
    assert_eq!(
        judge(&rule, "ZMIJ").await,
        Judgement {
            eligibility: Eligibility::Trusted,
            admitted_by: None,
        }
    );
    assert_eq!(source.calls(), 0);
}

#[tokio::test]
async fn permission_none_trusts_no_setter_by_permission() {
    let source = FakePermissions::new().with("boss", Some(RepoRole::Admin));
    let rule = rule(&[], TrustPermission::Off, &source);
    assert!(!rule.looks_up());
    assert_eq!(judge(&rule, "boss").await, UNTRUSTED);
    assert_eq!(source.calls(), 0);
}

#[tokio::test]
async fn an_unknown_permission_leaves_the_issue_untrusted() {
    let source = FakePermissions::new().with("writer", None);
    let rule = rule(&[], TrustPermission::Write, &source);
    assert_eq!(judge(&rule, "writer").await, UNTRUSTED);
    assert_eq!(judge(&rule, "stranger").await, UNTRUSTED);
    assert_eq!(source.calls(), 2);
}

#[tokio::test]
async fn an_unread_role_judges_as_unknown() {
    let source = FakePermissions::new().with("writer", Some(RepoRole::Write));
    let rule = rule(&[], TrustPermission::Write, &source);
    let judged = rule.judge(
        &[LABEL.to_owned()],
        &set_by("writer"),
        &super::Roles::default(),
    );
    assert_eq!(judged, UNTRUSTED);
}

#[tokio::test]
async fn an_own_app_setter_is_trusted_with_no_lookup() {
    let source = FakePermissions::new();
    let rule = rule(&[], TrustPermission::Write, &source);
    assert_eq!(
        judge(&rule, "Mintswarm-Dev-Keeper[bot]").await,
        Judgement {
            eligibility: Eligibility::Trusted,
            admitted_by: None,
        }
    );
    assert_eq!(source.calls(), 0);
}

#[tokio::test]
async fn admitted_by_is_the_role_of_the_trusted_setter() {
    let source = FakePermissions::new()
        .with("lead", Some(RepoRole::Admin))
        .with("writer", Some(RepoRole::Write));
    let rule = rule_of(
        &[LABEL, "ready"],
        &[],
        TrustPermission::Maintain,
        &source,
    );
    let mut setters = set_by("writer");
    setters.insert("ready", setter("lead"));
    let labels = [LABEL.to_owned(), "ready".to_owned()];
    assert_eq!(
        rule.judge_now(&labels, &setters).await,
        Judgement {
            eligibility: Eligibility::Trusted,
            admitted_by: Some(RepoRole::Admin),
        }
    );
    assert_eq!(judge(&rule, "writer").await, UNTRUSTED);
}

#[tokio::test]
async fn the_rule_of_a_trust_alone_looks_nothing_up() {
    let rule = TrustRule::from(Trust {
        labels: vec![LABEL.to_owned()],
        ..Trust::default()
    });
    assert!(!rule.looks_up());
    assert!(rule.roles_of(&[login("writer")]).await.is_empty());
}
