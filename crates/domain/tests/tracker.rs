//! The tracker's capability traits, their composition, and the shapes they read.

use mintswarm_domain::ids::{IssueNumber, PrNumber, RevId};
use mintswarm_domain::tracker::{
    Artifacts, Assignee, Assignments, CodeOwners, Collaborators, CommentEdits, Comments,
    Dependency, Direction, Fields, Issue, IssueType, Issues, KindSource, Kinds, LinkKind, Links,
    Login, Merges, PullLinks, Reactions, Reviews, Statuses, Tracker, TrackerBase, is_bot,
    is_keeper_app, skips_keeper_check,
};

// Checked at compile time: any type with every capability is a `Tracker`, and a `Tracker` has
// one unambiguous error.
#[expect(dead_code, reason = "compile-time checks, never called")]
const _: () = {
    fn is_tracker<T: Tracker>() {}

    fn composes<
        T: Issues + Links + PullLinks + Statuses + Comments + Artifacts + Assignments + Fields,
    >() {
        is_tracker::<T>()
    }

    fn one_error<T: Tracker>(error: T::Error) -> Box<dyn std::error::Error + Send + Sync> {
        Box::new(error)
    }

    // The capabilities outside `Tracker` share its one error, `T::Error`.
    async fn one_error_with_extras<
        T: Tracker + Reactions + CommentEdits + Collaborators + Reviews + CodeOwners + Merges,
    >(
        tracker: &T,
        token: &T::MergeToken,
    ) -> Result<(), T::Error> {
        tracker.read_status(IssueNumber(1)).await?;
        tracker.react_plus_one(1).await?;
        tracker.edit_comment(1, String::new()).await?;
        tracker.read_permission(Login("someone".into())).await?;
        tracker.read_reviews(PrNumber(1)).await?;
        tracker.read_codeowners(RevId("0".repeat(40))).await?;
        tracker
            .merge(token, PrNumber(1), RevId("0".repeat(40)), String::new())
            .await?;
        Ok(())
    }

    fn base<T: TrackerBase>() {}

    fn each_implies_the_base<
        T: Reactions,
        U: CommentEdits,
        V: Collaborators,
        W: Reviews,
        X: CodeOwners,
        Y: Merges,
    >() {
        base::<T>();
        base::<U>();
        base::<V>();
        base::<W>();
        base::<X>();
        base::<Y>();
    }
};

#[test]
fn link_kind_has_no_dependency_variants() {
    for kind in [LinkKind::Parent, LinkKind::SubItem, LinkKind::PullRequest] {
        let name = match kind {
            LinkKind::Parent => "parent",
            LinkKind::SubItem => "sub_item",
            LinkKind::PullRequest => "pull_request",
        };
        assert_eq!(serde_json::to_value(kind).unwrap(), name);
    }
}

#[test]
fn issue_carries_sub_issue_and_blocked_by_totals() {
    let issue = Issue {
        number: IssueNumber(5),
        title: "Title".into(),
        body: "Body".into(),
        state: "open".into(),
        labels: vec!["mintswarm".into()],
        issue_type: None,
        type_name: None,
        author: Login("someone".into()),
        author_is_bot: true,
        url: "https://example.com/owner/name/issues/5".into(),
        state_reason: None,
        sub_issues: 3,
        blocked_by: 1,
        assignees: Vec::new(),
        updated_at: None,
        closed_at: None,
    };
    let json = serde_json::to_value(&issue).unwrap();
    assert_eq!(json["sub_issues"], 3);
    assert_eq!(json["blocked_by"], 1);
    let back: Issue = serde_json::from_value(json).unwrap();
    assert_eq!(back, issue);
    assert_eq!((back.sub_issues, back.blocked_by), (3, 1));
}

#[test]
fn an_issue_without_the_bot_flag_reads_as_no_bot() {
    let mut json = serde_json::to_value(Issue {
        number: IssueNumber(5),
        title: "Title".into(),
        body: String::new(),
        state: "open".into(),
        labels: Vec::new(),
        issue_type: None,
        type_name: None,
        author: Login("someone".into()),
        author_is_bot: true,
        url: "https://example.com/owner/name/issues/5".into(),
        state_reason: None,
        sub_issues: 0,
        blocked_by: 0,
        assignees: Vec::new(),
        updated_at: None,
        closed_at: None,
    })
    .unwrap();
    json.as_object_mut().unwrap().remove("author_is_bot");
    let back: Issue = serde_json::from_value(json).unwrap();
    assert!(!back.author_is_bot);
}

#[test]
fn an_issue_without_a_type_name_reads_as_none() {
    let mut json = serde_json::to_value(Issue {
        number: IssueNumber(5),
        title: "Title".into(),
        body: String::new(),
        state: "open".into(),
        labels: Vec::new(),
        issue_type: None,
        type_name: Some("Goal".into()),
        author: Login("someone".into()),
        author_is_bot: false,
        url: "https://example.com/owner/name/issues/5".into(),
        state_reason: None,
        sub_issues: 0,
        blocked_by: 0,
        assignees: Vec::new(),
        updated_at: None,
        closed_at: None,
    })
    .unwrap();
    assert_eq!(json["type_name"], "Goal");
    json.as_object_mut().unwrap().remove("type_name");
    let back: Issue = serde_json::from_value(json).unwrap();
    assert_eq!(back.type_name, None);
}

#[test]
fn an_issue_without_assignees_or_times_reads_them_as_empty() {
    let mut json = serde_json::to_value(Issue {
        number: IssueNumber(5),
        title: "Title".into(),
        body: String::new(),
        state: "open".into(),
        labels: Vec::new(),
        issue_type: None,
        type_name: None,
        author: Login("someone".into()),
        author_is_bot: false,
        url: "https://example.com/owner/name/issues/5".into(),
        sub_issues: 0,
        blocked_by: 0,
        assignees: vec![Assignee {
            login: Login("someone".into()),
            bot: false,
        }],
        updated_at: Some("2026-12-01T10:00:00Z".into()),
        closed_at: Some("2026-12-02T10:00:00Z".into()),
        state_reason: None,
    })
    .unwrap();
    assert_eq!(json["assignees"][0]["login"], "someone");
    assert_eq!(json["updated_at"], "2026-12-01T10:00:00Z");
    let fields = json.as_object_mut().unwrap();
    for key in ["assignees", "updated_at", "closed_at"] {
        fields.remove(key);
    }
    let back: Issue = serde_json::from_value(json).unwrap();
    assert!(back.assignees.is_empty());
    assert_eq!(back.updated_at, None);
    assert_eq!(back.closed_at, None);
}

#[test]
fn is_bot_reads_the_type_and_the_login_suffix() {
    for (login, user_type, bot) in [
        ("x[bot]", None, true),
        ("x[BOT]", None, true),
        ("x[bot]", Some("User"), true),
        ("plain", Some("Bot"), true),
        ("other[bot]", Some("User"), true),
        ("plain", Some("User"), false),
        ("plain", None, false),
        ("bot", None, false),
        ("x[bot]y", None, false),
    ] {
        assert_eq!(is_bot(login, user_type), bot, "{login} {user_type:?}");
    }
}

#[test]
fn dependency_and_direction_round_trip() {
    let dependency = Dependency {
        repository: "owner/name".into(),
        number: IssueNumber(7),
        open: true,
    };
    let json = serde_json::to_value(&dependency).unwrap();
    let back: Dependency = serde_json::from_value(json).unwrap();
    assert_eq!(back, dependency);

    for (direction, name) in [
        (Direction::BlockedBy, "blocked_by"),
        (Direction::Blocking, "blocking"),
    ] {
        assert_eq!(serde_json::to_value(direction).unwrap(), name);
        assert_eq!(
            serde_json::from_value::<Direction>(name.into()).unwrap(),
            direction
        );
    }
}

fn names(pairs: &[(IssueType, &str)]) -> Vec<(IssueType, String)> {
    pairs
        .iter()
        .map(|(kind, name)| (*kind, (*name).to_owned()))
        .collect()
}

fn labels(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

#[test]
fn issue_type_kinds_match_the_type_ignoring_ascii_case() {
    let kinds = Kinds::issue_types(names(&[
        (IssueType::Design, "Design"),
        (IssueType::Plan, "Plan"),
        (IssueType::Implementation, "Task"),
    ]));
    assert_eq!(kinds.source(), KindSource::IssueTypes);
    assert_eq!(kinds.resolve(Some("design"), &[]), Some(IssueType::Design));
    assert_eq!(kinds.resolve(Some("PLAN"), &[]), Some(IssueType::Plan));
    assert_eq!(
        kinds.resolve(Some("Task"), &labels(&["Design"])),
        Some(IssueType::Implementation)
    );
    assert_eq!(kinds.resolve(Some("Idea"), &[]), None);
    assert_eq!(kinds.resolve(None, &labels(&["Design"])), None);
}

#[test]
fn label_kinds_take_the_first_matching_label() {
    let kinds = Kinds::labels(names(&[
        (IssueType::Design, "kind:design"),
        (IssueType::Implementation, "kind:task"),
    ]));
    assert_eq!(kinds.source(), KindSource::Labels);
    assert_eq!(
        kinds.resolve(None, &labels(&["other", "KIND:TASK", "kind:design"])),
        Some(IssueType::Implementation)
    );
    assert_eq!(
        kinds.resolve(Some("kind:design"), &labels(&["other"])),
        None
    );
    assert_eq!(kinds.resolve(None, &[]), None);
}

#[test]
fn empty_kinds_resolve_nothing() {
    let kinds = Kinds::issue_types([]);
    assert_eq!(kinds.resolve(Some("Design"), &[]), None);
}

#[test]
fn issue_type_has_exactly_three_variants() {
    // No wildcard: a fourth variant fails to compile here.
    for kind in [
        IssueType::Design,
        IssueType::Plan,
        IssueType::Implementation,
    ] {
        match kind {
            IssueType::Design | IssueType::Plan | IssueType::Implementation => {}
        }
    }
}

#[test]
fn goal_and_idea_round_trip_without_touching_resolve() {
    let work = names(&[
        (IssueType::Design, "Design"),
        (IssueType::Plan, "Plan"),
        (IssueType::Implementation, "Task"),
    ]);
    for (plain, with) in [
        (
            Kinds::issue_types(work.clone()),
            Kinds::issue_types(work.clone()),
        ),
        (Kinds::labels(work.clone()), Kinds::labels(work.clone())),
    ] {
        let with = with.with_goal("Goal".into()).with_idea("Idea".into());
        assert_eq!(with.goal(), Some("Goal"));
        assert_eq!(with.idea(), Some("Idea"));
        assert_eq!(plain.goal(), None);
        assert_eq!(plain.idea(), None);

        for name in ["Goal", "Idea"] {
            assert_eq!(with.resolve(Some(name), &[]), None);
            assert_eq!(with.resolve(None, &labels(&[name])), None);
        }
        for (name, kind) in [
            ("Design", IssueType::Design),
            ("Plan", IssueType::Plan),
            ("Task", IssueType::Implementation),
        ] {
            assert_eq!(
                with.resolve(Some(name), &labels(&[name])),
                plain.resolve(Some(name), &labels(&[name]))
            );
            assert_eq!(with.name_of(kind), plain.name_of(kind));
        }
    }
}

#[test]
fn skips_keeper_check_only_for_unrequired_keeper_runs() {
    let keeper = vec!["mintswarm-dev-keeper".to_owned()];
    let required = vec!["mintswarm/cla".to_owned()];
    let app = Some("mintswarm-dev-keeper");

    assert!(is_keeper_app(app, &keeper));
    assert!(!is_keeper_app(Some("github-actions"), &keeper));
    assert!(!is_keeper_app(None, &keeper));

    // A keeper App's run outside the list is skipped; a listed one is judged.
    assert!(skips_keeper_check(
        app,
        "mintswarm/review",
        &keeper,
        &required
    ));
    assert!(!skips_keeper_check(
        app,
        "mintswarm/cla",
        &keeper,
        &required
    ));
    // Names and slugs compare exactly.
    assert!(skips_keeper_check(app, "Mintswarm/CLA", &keeper, &required));
    assert!(!skips_keeper_check(
        Some("Mintswarm-Dev-Keeper"),
        "mintswarm/review",
        &keeper,
        &required
    ));

    // Another App's run is never skipped, whatever its name.
    for name in ["mintswarm/review", "mintswarm/cla", "rust-test"] {
        assert!(!skips_keeper_check(
            Some("github-actions"),
            name,
            &keeper,
            &required
        ));
        assert!(!skips_keeper_check(None, name, &keeper, &required));
    }

    // With no keeper Apps nothing is skipped.
    assert!(!skips_keeper_check(app, "mintswarm/review", &[], &required));
    assert!(!skips_keeper_check(app, "mintswarm/review", &[], &[]));
}
