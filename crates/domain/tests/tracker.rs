//! The tracker's capability traits, their composition, and the shapes they read.

use mintswarm_domain::ids::{IssueNumber, PrNumber, RevId};
use mintswarm_domain::source_ref::{RepoLocator, SourceRefs, Surface, neutralise};
use mintswarm_domain::tracker::{
    Artifacts, Assignee, Assignments, CodeOwners, Collaborators, CommentEdits, Comments,
    Dependency, Direction, Fields, Issue, IssueType, Issues, KindSource, Kinds, LabelChange,
    LabelSetter, LabelSetters, LinkKind, Links, Login, Merges, PullLinks, Reactions, RepoRole,
    Reviews, SetBy, Statuses, Tracker, TrackerBase, deciding_change, is_bot, is_keeper_app,
    skips_keeper_check,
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
        let landing = RepoLocator::parse("owner/repo").expect("a locator");
        let title = neutralise("", Surface::SquashTitle, &landing, &SourceRefs::empty());
        let message = neutralise("", Surface::SquashMessage, &landing, &SourceRefs::empty());
        tracker.read_pull_commits(PrNumber(1)).await?;
        tracker
            .merge(token, PrNumber(1), RevId("0".repeat(40)), title, message)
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
fn goal_idea_and_decision_round_trip_without_touching_resolve() {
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
        let with = with
            .with_goal("Goal".into())
            .with_idea("Idea".into())
            .with_decision("Decision".into());
        assert_eq!(with.goal(), Some("Goal"));
        assert_eq!(with.idea(), Some("Idea"));
        assert_eq!(with.decision(), Some("Decision"));
        assert_eq!(plain.goal(), None);
        assert_eq!(plain.idea(), None);
        assert_eq!(plain.decision(), None);

        for name in ["Goal", "Idea", "Decision"] {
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

fn setter(login: &str) -> LabelSetter {
    LabelSetter {
        login: Login(login.to_owned()),
        bot: is_bot(login, None),
    }
}

fn change(label: Option<&str>, added: bool, actor: Option<&str>) -> LabelChange {
    LabelChange {
        label: label.map(str::to_owned),
        added,
        actor: actor.map(setter),
    }
}

#[test]
fn a_labels_setter_is_the_actor_of_its_newest_change() {
    let ours = Some("mintswarm");
    let set = |actor| change(ours, true, Some(actor));
    let removed = change(ours, false, Some("zmij"));
    let other = change(Some("other"), true, Some("outsider"));
    let unnamed = change(None, true, Some("outsider"));
    let zmij = SetBy::Known(setter("zmij"));
    // Each row's changes are newest first.
    for (case, changes, expected) in [
        ("set", vec![set("zmij")], zmij.clone()),
        (
            "set by another",
            vec![set("outsider")],
            SetBy::Known(setter("outsider")),
        ),
        (
            "set by a bot",
            vec![set("bee[bot]")],
            SetBy::Known(LabelSetter {
                login: Login("bee[bot]".to_owned()),
                bot: true,
            }),
        ),
        (
            "removed and set again",
            vec![set("zmij"), removed.clone(), set("outsider")],
            zmij.clone(),
        ),
        ("removed last", vec![removed, set("zmij")], SetBy::Unknown),
        ("no event", Vec::new(), SetBy::Unknown),
        ("another label's", vec![other.clone()], SetBy::Unknown),
        (
            "no actor",
            vec![change(ours, true, None), set("zmij")],
            SetBy::Unknown,
        ),
        (
            "an unnamed label newer",
            vec![unnamed.clone(), set("zmij")],
            SetBy::Unknown,
        ),
        (
            "an unnamed label older",
            vec![other, set("zmij"), unnamed],
            zmij.clone(),
        ),
        (
            "another case",
            vec![change(Some("MintSwarm"), true, Some("zmij"))],
            zmij,
        ),
    ] {
        let found = SetBy::of(deciding_change("mintswarm", &changes));
        assert_eq!(found, expected, "{case}");
    }
}

#[test]
fn two_reads_of_an_issues_setters_merge_label_by_label() {
    let mut setters = LabelSetters::default();
    setters.insert("One", SetBy::Known(setter("zmij")));
    let mut other = LabelSetters::default();
    other.insert("one", SetBy::Unknown);
    other.insert("two", SetBy::Unknown);
    setters.merge(other);
    assert_eq!(setters.get("one"), Some(&SetBy::Known(setter("zmij"))));
    assert_eq!(setters.get("TWO"), Some(&SetBy::Unknown));
    assert_eq!(setters.get("three"), None);
}

#[test]
fn repo_roles_order_from_admin_down_to_no_access() {
    let order = [
        RepoRole::Admin,
        RepoRole::Maintain,
        RepoRole::Write,
        RepoRole::Triage,
        RepoRole::Read,
        RepoRole::NoAccess,
    ];
    for (i, role) in order.iter().enumerate() {
        for (j, min) in order.iter().enumerate() {
            assert_eq!(role.at_least(*min), i <= j, "{role:?} at least {min:?}");
        }
    }
}
