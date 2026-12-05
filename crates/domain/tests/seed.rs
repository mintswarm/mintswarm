//! The tracker seed's rules, design #848 §10: tracker resolution, row order, deduplication, the
//! 20-row cap, open-only neighbours and search rows, the left-out count and the table.

#![cfg(test)]

use std::collections::HashMap;

use mintswarm_domain::corpus::{
    CommentFacts, DecisionState, FactoryLogins, ItemFacts, ItemKey, ItemState, ItemType, Marks,
    Row, RowFacts, SEED_ROWS, Seed, SeedError, SeedInput, Status, Target, render_seed, select_seed,
};
use mintswarm_domain::hosting::Host;
use mintswarm_domain::ids::{IssueNumber, MappingName, TrackerKey};
use mintswarm_domain::project::{Tracker, TrackerRole};
use mintswarm_domain::source_ref::{Item, RepoLocator};
use mintswarm_domain::tracker::Login;

const ISSUE: u64 = 100;

fn tracker_key(key: &str) -> TrackerKey {
    TrackerKey::new(key).unwrap()
}

fn tracker(key: &str, locator: &str) -> Tracker {
    Tracker {
        tracker_key: tracker_key(key),
        kind: Host::Github,
        locator: locator.to_owned(),
        field_account: None,
        installation_id: None,
        role: TrackerRole::Tracking,
        mapping: MappingName::new("github-issues").unwrap(),
        target: None,
    }
}

fn one_tracker() -> Vec<Tracker> {
    vec![tracker("main", "acme/tracker")]
}

fn two_trackers() -> Vec<Tracker> {
    vec![
        tracker("main", "acme/tracker"),
        Tracker {
            role: TrackerRole::Source,
            target: Some(tracker_key("main")),
            ..tracker("up", "Upstream/Lib")
        },
    ]
}

fn key(tracker: &str, number: u64) -> ItemKey {
    ItemKey {
        tracker_key: tracker_key(tracker),
        number: IssueNumber(number),
    }
}

fn main(number: u64) -> ItemKey {
    key("main", number)
}

fn issue() -> ItemFacts {
    ItemFacts {
        tracker_key: tracker_key("main"),
        role: TrackerRole::Tracking,
        number: IssueNumber(ISSUE),
        title: "Seed rules".to_owned(),
        body: String::new(),
        status: Status::new(Some(ItemType::Implementation), ItemState::Open).unwrap(),
        labels: vec![],
        milestone: None,
        author: Login("someone".to_owned()),
        author_trusted: true,
        url: "https://github.com/acme/tracker/issues/100".to_owned(),
        created_at: "2026-12-05T10:00:00Z".to_owned(),
        closed_at: None,
        parent: None,
        blocked_by: vec![],
        decision_state: None,
    }
}

fn comment(id: u64, trusted: bool, body: &str) -> CommentFacts {
    CommentFacts {
        id,
        author: Login(format!("person{id}")),
        author_is_bot: false,
        author_trusted: trusted,
        body: body.to_owned(),
        created_at: "2026-12-05T11:00:00Z".to_owned(),
    }
}

fn facts(state: ItemState, title: &str) -> RowFacts {
    RowFacts {
        item_type: Some(ItemType::Implementation),
        state,
        marks: Marks::default(),
        title: title.to_owned(),
    }
}

/// The corpus the lookup reads: every item listed with its state.
#[derive(Default)]
struct Corpus(HashMap<ItemKey, RowFacts>);

impl Corpus {
    fn with(mut self, key: ItemKey, state: ItemState) -> Self {
        let title = format!("Item {}", key.number.0);
        self.0.insert(key, facts(state, &title));
        self
    }

    fn open(self, numbers: impl IntoIterator<Item = u64>) -> Self {
        numbers
            .into_iter()
            .fold(self, |corpus, n| corpus.with(main(n), ItemState::Open))
    }

    fn lookup(&self) -> impl Fn(&ItemKey) -> Option<RowFacts> + '_ {
        |key| self.0.get(key).cloned()
    }
}

struct Case {
    item: ItemFacts,
    comments: Vec<CommentFacts>,
    factory: FactoryLogins,
    trackers: Vec<Tracker>,
    sub_issues: Vec<ItemKey>,
    blocking: Vec<ItemKey>,
    siblings: Vec<ItemKey>,
    milestone: Vec<ItemKey>,
    search: Vec<ItemKey>,
}

impl Case {
    fn new(item: ItemFacts) -> Self {
        Case {
            item,
            comments: vec![],
            factory: FactoryLogins::default(),
            trackers: one_tracker(),
            sub_issues: vec![],
            blocking: vec![],
            siblings: vec![],
            milestone: vec![],
            search: vec![],
        }
    }

    fn select(&self, corpus: &Corpus) -> Result<Seed, SeedError> {
        let input = SeedInput {
            item: &self.item,
            comments: &self.comments,
            factory: &self.factory,
            trackers: &self.trackers,
            sub_issues: self.sub_issues.clone(),
            blocking: self.blocking.clone(),
            siblings: self.siblings.clone(),
            milestone: self.milestone.clone(),
            search: self.search.clone(),
        };
        select_seed(&input, corpus.lookup())
    }

    fn seed(&self, corpus: &Corpus) -> Seed {
        self.select(corpus).unwrap()
    }
}

fn targets(seed: &Seed) -> Vec<Target> {
    seed.rows.iter().map(|row| row.target.clone()).collect()
}

fn corpus_targets(keys: impl IntoIterator<Item = ItemKey>) -> Vec<Target> {
    keys.into_iter().map(Target::Corpus).collect()
}

fn outside(repository: &str, number: u64) -> Target {
    Target::Outside(Item {
        repository: RepoLocator::parse(repository).unwrap(),
        number,
    })
}

fn with_body(body: &str) -> ItemFacts {
    ItemFacts {
        body: body.to_owned(),
        ..issue()
    }
}

// Tracker resolution.

#[test]
fn project_tracker_resolves_by_locator_in_any_case() {
    let mut case = Case::new(with_body(
        "see UPSTREAM/lib#5 and https://github.com/upstream/LIB/pull/6",
    ));
    case.trackers = two_trackers();
    let corpus = Corpus::default()
        .with(key("up", 5), ItemState::Open)
        .with(key("up", 6), ItemState::Merged);
    let seed = case.seed(&corpus);
    assert_eq!(targets(&seed), corpus_targets([key("up", 5), key("up", 6)]));
    assert!(seed.rows.iter().all(|row| row.facts.is_some()));
}

#[test]
fn outside_repository_is_not_in_the_corpus() {
    let case = Case::new(with_body(
        "see other/lib#5 and https://github.com/other/lib/issues/6",
    ));
    let seed = case.seed(&Corpus::default());
    assert_eq!(
        targets(&seed),
        vec![outside("other/lib", 5), outside("other/lib", 6)]
    );
    assert!(seed.rows.iter().all(|row| row.facts.is_none()));
}

#[test]
fn bare_numbers_resolve_to_the_issue_tracker() {
    let mut item = with_body("see #7 and GH-8");
    item.tracker_key = tracker_key("up");
    let mut case = Case::new(item);
    case.trackers = two_trackers();
    let corpus = Corpus::default()
        .with(key("up", 7), ItemState::Open)
        .with(main(8), ItemState::Open);
    let seed = case.seed(&corpus);
    assert_eq!(targets(&seed), corpus_targets([key("up", 7), key("up", 8)]));
    // The corpus does not hold up#8, so it is listed with no facts.
    assert!(seed.rows[1].facts.is_none());
}

#[test]
fn missing_home_tracker_is_an_error() {
    let mut item = issue();
    item.tracker_key = tracker_key("gone");
    let case = Case::new(item);
    assert_eq!(
        case.select(&Corpus::default()),
        Err(SeedError::HomeTracker(tracker_key("gone")))
    );
}

#[test]
fn tracker_with_unreadable_locator_is_no_home() {
    let mut case = Case::new(issue());
    case.trackers = vec![tracker("main", "not a locator")];
    assert_eq!(
        case.select(&Corpus::default()),
        Err(SeedError::HomeTracker(tracker_key("main")))
    );
}

// Order.

#[test]
fn rows_come_in_step_order() {
    let mut item = with_body("mentions #9 and #3");
    item.title = "Seed #8".to_owned();
    item.parent = Some(IssueNumber(1));
    item.blocked_by = vec![IssueNumber(31), IssueNumber(30)];
    let mut case = Case::new(item);
    case.sub_issues = vec![main(21), main(20)];
    case.blocking = vec![main(41), main(40)];
    case.comments = vec![comment(1, true, "and #10")];
    case.siblings = vec![main(51), main(50)];
    case.milestone = vec![main(61), main(60)];
    case.search = vec![main(72), main(71)];
    let corpus = Corpus::default().open([
        1, 3, 8, 9, 10, 20, 21, 30, 31, 40, 41, 50, 51, 60, 61, 71, 72,
    ]);
    let seed = case.seed(&corpus);
    let numbers: Vec<u64> = seed
        .rows
        .iter()
        .map(|row| match &row.target {
            Target::Corpus(key) => key.number.0,
            Target::Outside(item) => item.number,
        })
        .collect();
    assert_eq!(
        numbers,
        vec![
            1, 20, 21, 30, 31, 40, 41, 8, 9, 3, 10, 50, 51, 60, 61, 72, 71
        ]
    );
    assert_eq!(seed.left_out, 0);
}

#[test]
fn untrusted_body_is_not_read() {
    let mut item = with_body("see #5");
    item.author_trusted = false;
    item.title = "about #6".to_owned();
    let case = Case::new(item);
    let seed = case.seed(&Corpus::default().open([5, 6]));
    assert_eq!(targets(&seed), corpus_targets([main(6)]));
}

#[test]
fn unindexed_comments_are_not_read() {
    let mut case = Case::new(issue());
    case.comments = vec![
        comment(1, false, "see #5"),
        comment(2, true, "see #6"),
        CommentFacts {
            author_is_bot: true,
            ..comment(3, true, "see #7")
        },
    ];
    let seed = case.seed(&Corpus::default().open([5, 6, 7]));
    assert_eq!(targets(&seed), corpus_targets([main(6)]));
}

#[test]
fn mentions_in_code_are_not_read() {
    let case = Case::new(with_body("`#5` and\n\n```\n#6\n```\n\nthen #7"));
    let seed = case.seed(&Corpus::default().open([5, 6, 7]));
    assert_eq!(targets(&seed), corpus_targets([main(7)]));
}

// Deduplication.

#[test]
fn an_item_appears_once_across_steps() {
    let mut item = with_body("see #5, #5 and https://github.com/acme/tracker/issues/5");
    item.parent = Some(IssueNumber(5));
    let mut case = Case::new(item);
    case.siblings = vec![main(5), main(6)];
    case.milestone = vec![main(6), main(5)];
    case.search = vec![main(5), main(6), main(7)];
    let seed = case.seed(&Corpus::default().open([5, 6, 7]));
    assert_eq!(targets(&seed), corpus_targets([main(5), main(6), main(7)]));
}

#[test]
fn outside_item_appears_once_in_any_case() {
    let case = Case::new(with_body(
        "see other/lib#5, Other/Lib#5 and https://github.com/OTHER/lib/issues/5",
    ));
    let seed = case.seed(&Corpus::default());
    assert_eq!(targets(&seed), vec![outside("other/lib", 5)]);
}

#[test]
fn the_issue_itself_is_never_a_row() {
    let mut item = with_body("this is #100");
    item.blocked_by = vec![IssueNumber(ISSUE)];
    let mut case = Case::new(item);
    case.sub_issues = vec![main(ISSUE)];
    case.siblings = vec![main(ISSUE)];
    case.milestone = vec![main(ISSUE)];
    case.search = vec![main(ISSUE)];
    let seed = case.seed(&Corpus::default().open([ISSUE]));
    assert!(seed.rows.is_empty());
    assert_eq!(seed.left_out, 0);
}

// The cap.

#[test]
fn never_more_than_twenty_rows() {
    let mut case = Case::new(issue());
    case.sub_issues = (1..=25).map(main).collect();
    case.siblings = (101..=125).map(main).collect();
    case.milestone = (201..=225).map(main).collect();
    case.search = (301..=325).map(main).collect();
    let corpus =
        Corpus::default().open((1..=25).chain(101..=125).chain(201..=225).chain(301..=325));
    let seed = case.seed(&corpus);
    assert_eq!(seed.rows.len(), SEED_ROWS);
    assert_eq!(targets(&seed), corpus_targets((1..=20).map(main)));
    assert_eq!(seed.left_out, 5 + 25 + 25);
}

#[test]
fn neighbours_fill_what_references_leave() {
    let mut case = Case::new(issue());
    case.sub_issues = (1..=15).map(main).collect();
    case.siblings = (101..=110).map(main).collect();
    case.search = (301..=305).map(main).collect();
    let corpus = Corpus::default().open((1..=15).chain(101..=110).chain(301..=305));
    let seed = case.seed(&corpus);
    assert_eq!(seed.rows.len(), SEED_ROWS);
    assert_eq!(
        targets(&seed),
        corpus_targets((1..=15).chain(101..=105).map(main))
    );
    assert_eq!(seed.left_out, 5);
}

#[test]
fn search_fills_what_is_left() {
    let mut case = Case::new(issue());
    case.sub_issues = (1..=15).map(main).collect();
    case.search = (301..=330).map(main).collect();
    let corpus = Corpus::default().open((1..=15).chain(301..=330));
    let seed = case.seed(&corpus);
    assert_eq!(seed.rows.len(), SEED_ROWS);
    assert_eq!(
        targets(&seed),
        corpus_targets((1..=15).chain(301..=305).map(main))
    );
    assert_eq!(seed.left_out, 0);
}

// States.

#[test]
fn closed_and_merged_items_appear_as_references() {
    let mut item = with_body("see #3");
    item.parent = Some(IssueNumber(1));
    item.blocked_by = vec![IssueNumber(2)];
    let case = Case::new(item);
    let corpus = Corpus::default()
        .with(main(1), ItemState::Closed)
        .with(main(2), ItemState::Closed)
        .with(main(3), ItemState::Merged);
    let seed = case.seed(&corpus);
    assert_eq!(targets(&seed), corpus_targets([main(1), main(2), main(3)]));
    let states: Vec<ItemState> = seed
        .rows
        .iter()
        .map(|row| row.facts.as_ref().unwrap().state)
        .collect();
    assert_eq!(
        states,
        vec![ItemState::Closed, ItemState::Closed, ItemState::Merged]
    );
}

#[test]
fn closed_and_merged_items_are_never_neighbours_or_search_rows() {
    let mut case = Case::new(issue());
    case.siblings = vec![main(1), main(2), main(3)];
    case.milestone = vec![main(4), main(5)];
    case.search = vec![main(6), main(7), main(8), main(9)];
    let corpus = Corpus::default()
        .with(main(1), ItemState::Closed)
        .with(main(2), ItemState::Merged)
        .with(main(3), ItemState::Open)
        .with(main(4), ItemState::Closed)
        .with(main(5), ItemState::Open)
        .with(main(6), ItemState::Merged)
        .with(main(7), ItemState::Closed)
        .with(main(8), ItemState::Open);
    let seed = case.seed(&corpus);
    // 9 is not in the corpus, so it is no search row either.
    assert_eq!(targets(&seed), corpus_targets([main(3), main(5), main(8)]));
}

#[test]
fn a_closed_sibling_can_still_be_a_reference() {
    let mut case = Case::new(with_body("see #2"));
    case.siblings = vec![main(2)];
    let seed = case.seed(&Corpus::default().with(main(2), ItemState::Closed));
    assert_eq!(targets(&seed), corpus_targets([main(2)]));
}

// The left-out count.

#[test]
fn left_out_counts_distinct_candidates() {
    let mut case = Case::new(issue());
    // 22 distinct references, written twice over.
    case.sub_issues = (1..=22).chain(1..=22).map(main).collect();
    let seed = case.seed(&Corpus::default().open(1..=22));
    assert_eq!(seed.left_out, 2);
}

#[test]
fn left_out_counts_references_not_in_the_corpus() {
    let body: String = (1..=19).map(|n| format!("other/lib#{n} ")).collect();
    let mut case = Case::new(with_body(&body));
    case.sub_issues = vec![main(500), main(501), main(502)];
    let seed = case.seed(&Corpus::default());
    assert_eq!(seed.rows.len(), SEED_ROWS);
    assert_eq!(seed.left_out, 2);
}

#[test]
fn left_out_counts_neighbour_overflow() {
    let mut case = Case::new(issue());
    case.milestone = (1..=23).map(main).collect();
    let seed = case.seed(&Corpus::default().open(1..=23));
    assert_eq!(seed.left_out, 3);
}

#[test]
fn search_overflow_is_not_counted() {
    let mut case = Case::new(issue());
    case.search = (1..=40).map(main).collect();
    let seed = case.seed(&Corpus::default().open(1..=40));
    assert_eq!(seed.rows.len(), SEED_ROWS);
    assert_eq!(seed.left_out, 0);
}

// Rendering.

const CLOSING_0: &str =
    "0 more rows were left out; run msw-tracker search or msw-tracker view N to see them.\n";

fn corpus_row(tracker: &str, number: u64, row_facts: RowFacts) -> Row {
    Row {
        target: Target::Corpus(key(tracker, number)),
        facts: Some(row_facts),
    }
}

fn single(rows: Vec<Row>, left_out: usize) -> Seed {
    Seed {
        rows,
        left_out,
        multi_tracker: false,
    }
}

/// The cells of one table line, split at each `|` not escaped by a backslash.
fn cells(line: &str) -> Vec<String> {
    let inner = line
        .strip_prefix("| ")
        .and_then(|l| l.strip_suffix(" |"))
        .expect("a table line");
    let mut out = vec![String::new()];
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                out.last_mut().unwrap().push(c);
                if let Some(next) = chars.next() {
                    out.last_mut().unwrap().push(next);
                }
            }
            '|' => out.push(String::new()),
            c => out.last_mut().unwrap().push(c),
        }
    }
    out.iter().map(|cell| cell.trim().to_owned()).collect()
}

#[test]
fn empty_seed_renders_header_and_closing_line() {
    assert_eq!(
        render_seed(&single(vec![], 0)),
        format!("| # | Type | State | Title |\n| --- | --- | --- | --- |\n\n{CLOSING_0}")
    );
}

#[test]
fn single_tracker_table() {
    let rows = vec![corpus_row("main", 7, facts(ItemState::Open, "First"))];
    assert_eq!(
        render_seed(&single(rows, 3)),
        "| # | Type | State | Title |\n| --- | --- | --- | --- |\n\
         | 7 | implementation | open | First |\n\
         \n3 more rows were left out; run msw-tracker search or msw-tracker view N to see them.\n"
    );
}

#[test]
fn multi_tracker_table() {
    let seed = Seed {
        rows: vec![
            corpus_row("up", 7, facts(ItemState::Closed, "Upstream")),
            Row {
                target: outside("other/lib", 5),
                facts: None,
            },
        ],
        left_out: 0,
        multi_tracker: true,
    };
    assert_eq!(
        render_seed(&seed),
        format!(
            "| Tracker | # | Type | State | Title |\n| --- | --- | --- | --- | --- |\n\
             | up | 7 | implementation | closed | Upstream |\n\
             | - | other/lib#5 | - | not in the corpus |  |\n\
             \n{CLOSING_0}"
        )
    );
}

#[test]
fn not_in_the_corpus_rows() {
    let rows = vec![
        Row {
            target: outside("Other/Lib", 5),
            facts: None,
        },
        Row {
            target: Target::Corpus(main(9)),
            facts: None,
        },
    ];
    let text = render_seed(&single(rows, 0));
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[2], "| Other/Lib#5 | - | not in the corpus |  |");
    assert_eq!(lines[3], "| 9 | - | not in the corpus |  |");
}

#[test]
fn type_and_marks() {
    let row = |item_type, marks| {
        corpus_row(
            "main",
            1,
            RowFacts {
                item_type,
                state: ItemState::Open,
                marks,
                title: "T".to_owned(),
            },
        )
    };
    let rows = vec![
        row(None, Marks::default()),
        row(
            Some(ItemType::Idea),
            Marks {
                ungroomed: true,
                ..Marks::default()
            },
        ),
        row(
            Some(ItemType::Decision),
            Marks {
                decision: Some(Some(DecisionState::Superseded)),
                source: true,
                ..Marks::default()
            },
        ),
        row(
            Some(ItemType::Decision),
            Marks {
                decision: Some(None),
                ..Marks::default()
            },
        ),
    ];
    let text = render_seed(&single(rows, 0));
    let types: Vec<String> = text
        .lines()
        .skip(2)
        .take(4)
        .map(|line| cells(line)[1].clone())
        .collect();
    assert_eq!(
        types,
        vec![
            "none",
            "idea, ungroomed",
            "decision, decision (superseded), source",
            "decision, decision",
        ]
    );
}

#[test]
fn titles_are_escaped_into_one_cell() {
    let cases = [
        ("a | b", "a \\| b"),
        ("already \\| escaped", "already \\\\\\| escaped"),
        ("trailing \\", "trailing \\\\"),
        ("line\nbreak", "line break"),
        ("carriage\rreturn", "carriage return"),
        ("crlf\r\nend", "crlf end"),
        ("two\n\nbreaks", "two  breaks"),
    ];
    for (title, escaped) in cases {
        let rows = vec![corpus_row("main", 4, facts(ItemState::Open, title))];
        let text = render_seed(&single(rows, 0));
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            lines[2],
            format!("| 4 | implementation | open | {escaped} |"),
            "{title:?}"
        );
        assert_eq!(cells(lines[2]).len(), cells(lines[0]).len(), "{title:?}");
        assert_eq!(cells(lines[2])[3], escaped, "{title:?}");
    }
}

#[test]
fn rendered_count_matches_the_seed() {
    let mut case = Case::new(issue());
    case.sub_issues = (1..=27).map(main).collect();
    let seed = case.seed(&Corpus::default().open(1..=27));
    assert!(render_seed(&seed).ends_with(
        "\n7 more rows were left out; run msw-tracker search or msw-tracker view N to see them.\n"
    ));
}
