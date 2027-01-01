//! The lexical SQL reading, the narrowing detector, the code floor narrowing detector and the
//! reading of a list of files, on in-memory SQL.

#![cfg(test)]

use mintswarm_core::migrations::narrowing::{
    Advisory, CodeFloorNarrowing, Name, Narrowing, Object, Places, Reading, code_floor_reading,
    covers, pending_places, read, read_files, stored,
};
use mintswarm_core::migrations::sql::{Kind, LexError, Statement, Token, classify, split};

const FIRST: &str = "mintswarm/migrations/20260101000000_first.up.sql";
const SECOND: &str = "mintswarm/migrations/20260102000000_second.up.sql";
const THIRD: &str = "mintswarm/migrations/20260103000000_third.up.sql";

fn statements(text: &str) -> Vec<Statement> {
    split(text).expect("the text splits")
}

fn one(text: &str) -> Statement {
    let mut statements = statements(text);
    assert_eq!(statements.len(), 1, "one statement in {text:?}");
    statements.remove(0)
}

fn reading(text: &str) -> Reading {
    read(&one(text))
}

fn narrowings(text: &str) -> Vec<(Narrowing, Object)> {
    reading(text).narrowings
}

fn name(name: &str) -> Name {
    Name::unqualified(name)
}

fn relation(table: &str) -> Object {
    Object::Relation(name(table))
}

fn column(table: &str, column: &str) -> Object {
    Object::Column(name(table), column.to_owned())
}

fn lex_error(text: &str) -> LexError {
    split(text).expect_err("the text is refused")
}

// The lexer.

#[test]
fn statements_split_on_semicolons_outside_everything_else() {
    let all = statements(
        "-- migrate: no-transaction\nCREATE TABLE a (x text DEFAULT ';');\n;\n\
         /* ; */ SELECT \";\" FROM a; DO $$ BEGIN; END $$;\nSELECT 1",
    );
    let texts: Vec<&str> = all
        .iter()
        .map(|statement| statement.text.as_str())
        .collect();
    assert_eq!(
        texts,
        [
            "CREATE TABLE a (x text DEFAULT ';')",
            "SELECT \";\" FROM a",
            "DO $$ BEGIN; END $$",
            "SELECT 1",
        ]
    );
    let lines: Vec<usize> = all.iter().map(|statement| statement.line).collect();
    assert_eq!(lines, [2, 4, 4, 5]);
}

#[test]
fn the_display_text_drops_comments_and_collapses_whitespace() {
    let statement = one("ALTER   TABLE\n\tjobs -- trailing\n  DROP /* inner */ COLUMN x");
    assert_eq!(statement.text, "ALTER TABLE jobs DROP COLUMN x");
    assert_eq!(statement.line, 1);
}

#[test]
fn a_statements_span_is_its_source_text() {
    let text = "INSERT INTO a VALUES ('x  y\nž');\n-- A comment.\n  CREATE TABLE b (id int) ;\nSELECT U&\"a b\" FROM c";
    let spans: Vec<&str> = statements(text)
        .iter()
        .map(|statement| &text[statement.span.clone()])
        .collect();
    assert_eq!(
        spans,
        [
            "INSERT INTO a VALUES ('x  y\nž')",
            "CREATE TABLE b (id int)",
            "SELECT U&\"a b\" FROM c",
        ]
    );
}

#[test]
fn block_comments_nest() {
    let statement = one("/* outer /* inner */ DROP TABLE a; */ SELECT 1");
    assert_eq!(classify(&statement), Kind::Data);
    assert_eq!(
        lex_error("SELECT 1; /* outer /* inner */ still open"),
        LexError::UnterminatedComment { line: 1 }
    );
}

#[test]
fn literal_forms_become_one_token_with_a_plain_value_only() {
    assert_eq!(
        one("SELECT 'it''s'").tokens,
        [
            Token::Word("select".to_owned()),
            Token::Literal(Some("it's".to_owned()))
        ]
    );
    for text in [
        "SELECT E'it\\'s'",
        "SELECT e'\\\\'",
        "SELECT U&'d\\0061t'",
        "SELECT B'1010'",
        "SELECT X'1F'",
        "SELECT N'x'",
    ] {
        assert_eq!(
            one(text).tokens,
            [Token::Word("select".to_owned()), Token::Literal(None)],
            "{text}"
        );
    }
}

#[test]
fn quoted_identifiers_are_kept_as_written() {
    assert_eq!(
        one("SELECT \"My \"\"Table\"\"\", U&\"x\"").tokens,
        [
            Token::Word("select".to_owned()),
            Token::Quoted("My \"Table\"".to_owned()),
            Token::Symbol(','),
            Token::Quoted("x".to_owned()),
        ]
    );
}

#[test]
fn unquoted_words_fold_to_lower_case_and_keep_dollars() {
    assert_eq!(
        one("SeLeCt a$b").tokens,
        [
            Token::Word("select".to_owned()),
            Token::Word("a$b".to_owned())
        ]
    );
}

#[test]
fn a_positional_parameter_is_not_a_dollar_quote() {
    assert_eq!(
        one("SELECT $1, $2").tokens,
        [
            Token::Word("select".to_owned()),
            Token::Param("1".to_owned()),
            Token::Symbol(','),
            Token::Param("2".to_owned()),
        ]
    );
    assert_eq!(
        one("SELECT $fn$ ; $1 $$ $fn$").tokens,
        [Token::Word("select".to_owned()), Token::DollarBody]
    );
}

#[test]
fn unterminated_forms_are_refused_with_their_line() {
    assert_eq!(
        lex_error("SELECT 1;\nSELECT 'open"),
        LexError::UnterminatedLiteral { line: 2 }
    );
    assert_eq!(
        lex_error("SELECT E'open\\'"),
        LexError::UnterminatedLiteral { line: 1 }
    );
    assert_eq!(
        lex_error("\n\nSELECT \"open"),
        LexError::UnterminatedQuotedIdentifier { line: 3 }
    );
    assert_eq!(
        lex_error("DO $body$ BEGIN END $other$"),
        LexError::UnterminatedDollarQuote { line: 1 }
    );
    assert_eq!(
        lex_error("/* open"),
        LexError::UnterminatedComment { line: 1 }
    );
}

#[test]
fn a_begin_atomic_body_is_refused() {
    let error = lex_error(
        "CREATE FUNCTION f() RETURNS int LANGUAGE sql\nBEGIN /* gap */ ATOMIC SELECT 1; END",
    );
    assert_eq!(error, LexError::AtomicBody { line: 2 });
    assert_eq!(error.line(), 2);
    assert!(split("BEGIN; SELECT atomic FROM t").is_ok());
}

// The classifier.

#[test]
fn each_statement_is_classified() {
    for text in [
        "INSERT INTO t VALUES (1)",
        "UPDATE t SET x = 1",
        "DELETE FROM t",
        "MERGE INTO t USING s ON true WHEN MATCHED THEN DELETE",
        "COPY t FROM STDIN",
        "SELECT 1",
        "WITH a AS (SELECT 1) SELECT * FROM a",
        "DO $$ BEGIN END $$",
        "CALL p()",
    ] {
        assert_eq!(classify(&one(text)), Kind::Data, "{text}");
    }
    for text in [
        "GRANT SELECT ON t TO r",
        "REVOKE SELECT ON t FROM r",
        "ALTER DEFAULT PRIVILEGES GRANT SELECT ON TABLES TO r",
    ] {
        assert_eq!(classify(&one(text)), Kind::GrantOrRevoke, "{text}");
    }
    for text in [
        "CREATE TABLE t (x int)",
        "ALTER TABLE t ADD COLUMN y int",
        "DROP TABLE t",
        "TRUNCATE t",
        "SET lock_timeout = 0",
        "FROBNICATE t",
        "ALTER DEFAULT x",
    ] {
        assert_eq!(classify(&one(text)), Kind::Ddl, "{text}");
    }
}

// The detector.

#[test]
fn each_narrowing_form_is_reported_with_its_object() {
    use Narrowing::*;
    let ty = |name: &str| Object::Type(Name::unqualified(name));
    let function = |name: &str| Object::Function(Name::unqualified(name));
    let cases: Vec<(&str, Vec<(Narrowing, Object)>)> = vec![
        ("DROP TABLE jobs", vec![(Drop, relation("jobs"))]),
        (
            "DROP TABLE IF EXISTS a, other.b CASCADE",
            vec![
                (Drop, relation("a")),
                (Drop, Object::Relation(Name::new("other", "b"))),
                (Drop, Object::Dependants("DROP TABLE CASCADE".to_owned())),
            ],
        ),
        ("DROP VIEW v", vec![(Drop, relation("v"))]),
        ("DROP MATERIALIZED VIEW m", vec![(Drop, relation("m"))]),
        ("DROP SEQUENCE s", vec![(Drop, relation("s"))]),
        ("DROP TYPE t", vec![(Drop, ty("t"))]),
        ("DROP DOMAIN d", vec![(Drop, ty("d"))]),
        (
            "DROP FUNCTION f(int, text), g",
            vec![(Drop, function("f")), (Drop, function("g"))],
        ),
        ("DROP PROCEDURE p()", vec![(Drop, function("p"))]),
        (
            "DROP SCHEMA IF EXISTS s RESTRICT",
            vec![(Drop, Object::Schema("s".to_owned()))],
        ),
        (
            "ALTER TABLE jobs DROP COLUMN IF EXISTS x",
            vec![(Drop, column("jobs", "x"))],
        ),
        ("ALTER TABLE jobs DROP x", vec![(Drop, column("jobs", "x"))]),
        (
            "ALTER TABLE IF EXISTS ONLY jobs ALTER COLUMN x SET NOT NULL",
            vec![(SetNotNull, column("jobs", "x"))],
        ),
        (
            "ALTER TABLE jobs ALTER x TYPE bigint",
            vec![(ColumnType, column("jobs", "x"))],
        ),
        (
            "ALTER TABLE jobs ALTER COLUMN x SET DATA TYPE bigint USING x::bigint",
            vec![(ColumnType, column("jobs", "x"))],
        ),
        (
            "ALTER TABLE jobs ADD COLUMN y int NOT NULL",
            vec![(NotNullColumnWithoutDefault, column("jobs", "y"))],
        ),
        (
            "ALTER TABLE jobs ADD y int UNIQUE",
            vec![(UniqueConstraint, relation("jobs"))],
        ),
        (
            "ALTER TABLE jobs ADD COLUMN y int PRIMARY KEY",
            vec![(UniqueConstraint, relation("jobs"))],
        ),
        (
            "ALTER TABLE jobs ADD CONSTRAINT u UNIQUE (x)",
            vec![(UniqueConstraint, relation("jobs"))],
        ),
        (
            "ALTER TABLE jobs ADD PRIMARY KEY (x)",
            vec![(UniqueConstraint, relation("jobs"))],
        ),
        (
            "ALTER TABLE jobs ADD EXCLUDE USING gist (r WITH &&)",
            vec![(UniqueConstraint, relation("jobs"))],
        ),
        (
            "ALTER TABLE jobs RENAME TO tasks",
            vec![(Rename, relation("jobs"))],
        ),
        (
            "ALTER TABLE jobs RENAME COLUMN x TO y",
            vec![(Rename, column("jobs", "x"))],
        ),
        (
            "ALTER TABLE jobs RENAME x TO y",
            vec![(Rename, column("jobs", "x"))],
        ),
        (
            "ALTER TABLE jobs RENAME CONSTRAINT c TO d",
            vec![(Rename, Object::Constraint(name("jobs"), "c".to_owned()))],
        ),
        (
            "ALTER TABLE jobs SET SCHEMA other",
            vec![(SetSchema, relation("jobs"))],
        ),
        ("ALTER VIEW v RENAME TO w", vec![(Rename, relation("v"))]),
        (
            "ALTER MATERIALIZED VIEW IF EXISTS m RENAME COLUMN a TO b",
            vec![(Rename, column("m", "a"))],
        ),
        (
            "ALTER SEQUENCE s SET SCHEMA other",
            vec![(SetSchema, relation("s"))],
        ),
        ("ALTER TYPE t RENAME TO u", vec![(Rename, ty("t"))]),
        ("ALTER TYPE t SET SCHEMA other", vec![(SetSchema, ty("t"))]),
        (
            "ALTER TYPE mood RENAME VALUE 'sad' TO 'blue'",
            vec![(EnumValueRename, ty("mood"))],
        ),
        (
            "ALTER TYPE pair ADD ATTRIBUTE c int, DROP ATTRIBUTE IF EXISTS d",
            vec![(AttributeChange, ty("pair")), (AttributeChange, ty("pair"))],
        ),
        (
            "ALTER TYPE pair ALTER ATTRIBUTE a TYPE bigint",
            vec![(AttributeChange, ty("pair"))],
        ),
        (
            "ALTER TYPE pair RENAME ATTRIBUTE a TO b",
            vec![(AttributeChange, ty("pair"))],
        ),
        (
            "ALTER DOMAIN d ADD CONSTRAINT positive CHECK (VALUE > 0)",
            vec![(DomainConstraint, ty("d"))],
        ),
        (
            "ALTER DOMAIN d SET NOT NULL",
            vec![(DomainConstraint, ty("d"))],
        ),
        (
            "ALTER DOMAIN d RENAME CONSTRAINT a TO b",
            vec![(Rename, Object::Constraint(name("d"), "a".to_owned()))],
        ),
        ("ALTER DOMAIN d RENAME TO e", vec![(Rename, ty("d"))]),
        (
            "ALTER DOMAIN d SET SCHEMA other",
            vec![(SetSchema, ty("d"))],
        ),
        (
            "ALTER FUNCTION f(int) RENAME TO g",
            vec![(Rename, function("f"))],
        ),
        (
            "ALTER PROCEDURE p SET SCHEMA other",
            vec![(SetSchema, function("p"))],
        ),
        (
            "ALTER SCHEMA s RENAME TO t",
            vec![(Rename, Object::Schema("s".to_owned()))],
        ),
        (
            "CREATE UNIQUE INDEX jobs_x ON jobs (x)",
            vec![(UniqueIndex, relation("jobs"))],
        ),
        (
            "CREATE UNIQUE INDEX CONCURRENTLY IF NOT EXISTS ON ONLY other.jobs (x)",
            vec![(UniqueIndex, Object::Relation(Name::new("other", "jobs")))],
        ),
        (
            "ALTER TABLE jobs ADD COLUMN y int, ALTER COLUMN x SET NOT NULL, DROP COLUMN z",
            vec![
                (SetNotNull, column("jobs", "x")),
                (Drop, column("jobs", "z")),
            ],
        ),
        (
            "ALTER TABLE \"Jobs\" DROP COLUMN \"X\"",
            vec![(
                Drop,
                Object::Column(Name::unqualified("Jobs"), "X".to_owned()),
            )],
        ),
    ];
    for (text, expected) in cases {
        assert_eq!(narrowings(text), expected, "{text}");
    }
}

#[test]
fn not_narrowing_forms_report_nothing() {
    for text in [
        "ALTER TYPE mood ADD VALUE 'happy'",
        "ALTER TABLE jobs DROP CONSTRAINT c",
        "DROP INDEX jobs_x",
        "DROP TRIGGER t ON jobs",
        "ALTER TABLE jobs ALTER COLUMN x DROP NOT NULL",
        "ALTER TABLE jobs ALTER COLUMN x SET DEFAULT 0",
        "ALTER TABLE jobs ALTER COLUMN x DROP DEFAULT",
        "ALTER TABLE jobs ALTER CONSTRAINT c DEFERRABLE",
        "ALTER TABLE jobs SET (fillfactor = 70)",
        "GRANT SELECT ON jobs TO r",
        "REVOKE SELECT ON jobs FROM r",
        "COMMENT ON TABLE jobs IS 'DROP TABLE jobs'",
        "ALTER TRIGGER t ON jobs RENAME TO u",
        "ALTER TABLE jobs ADD COLUMN y int",
        "ALTER TABLE jobs ADD COLUMN y int NOT NULL DEFAULT 0",
        "ALTER TABLE jobs ADD COLUMN y bigint NOT NULL GENERATED ALWAYS AS IDENTITY",
        "ALTER TABLE jobs ADD COLUMN y int CHECK (y IS NOT NULL)",
        "CREATE INDEX jobs_x ON jobs (x)",
        "ALTER DOMAIN d DROP CONSTRAINT c",
        "ALTER DOMAIN d DROP NOT NULL",
        "ALTER DOMAIN d SET DEFAULT 0",
        "ALTER DOMAIN d VALIDATE CONSTRAINT c",
        "CREATE TABLE jobs (x int NOT NULL UNIQUE)",
        "UPDATE jobs SET x = 1",
        "DELETE FROM jobs",
    ] {
        assert_eq!(narrowings(text), [], "{text}");
    }
}

#[test]
fn narrowing_inside_comments_literals_and_dollar_bodies_is_not_reported() {
    for text in [
        "SELECT 1 -- ; DROP TABLE jobs\n",
        "SELECT 1 /* a /* ; DROP TABLE jobs */ ; ALTER TABLE jobs DROP COLUMN x */",
        "SELECT '; DROP TABLE jobs'",
        "SELECT E'\\'; DROP TABLE jobs'",
        "SELECT $$; DROP TABLE jobs$$",
        "CREATE FUNCTION f() RETURNS void LANGUAGE sql AS $fn$ ; DROP TABLE jobs $fn$",
        "DO $$ BEGIN DROP TABLE jobs; ALTER TABLE jobs DROP COLUMN x; END $$",
    ] {
        for statement in statements(text) {
            assert_eq!(read(&statement).narrowings, [], "{text}");
        }
    }
}

#[test]
fn check_and_foreign_key_are_advisory() {
    for (text, advisory) in [
        (
            "ALTER TABLE jobs ADD CONSTRAINT positive CHECK (x > 0)",
            Advisory::Check,
        ),
        ("ALTER TABLE jobs ADD CHECK (x > 0)", Advisory::Check),
        (
            "ALTER TABLE jobs ADD FOREIGN KEY (r) REFERENCES runs (id)",
            Advisory::ForeignKey,
        ),
        (
            "ALTER TABLE jobs ADD COLUMN r int REFERENCES runs (id)",
            Advisory::ForeignKey,
        ),
    ] {
        let found = reading(text);
        assert_eq!(found.narrowings, [], "{text}");
        assert_eq!(found.advisories, [(advisory, relation("jobs"))], "{text}");
        let found = code_floor_reading(&[], &[(FIRST, text)]);
        assert!(found.narrowings.is_empty(), "{text}");
        assert_eq!(found.advisories.len(), 1, "{text}");
        assert_eq!(found.advisories[0].advisory, advisory);
        assert_eq!(found.advisories[0].object, relation("jobs"));
        assert_eq!(found.advisories[0].file, FIRST);
    }
}

#[test]
fn creations_are_reported_and_conditional_creates_create_nothing() {
    let cases: Vec<(&str, Vec<Object>)> = vec![
        ("CREATE TABLE jobs (x int)", vec![relation("jobs")]),
        (
            "CREATE UNLOGGED TABLE other.jobs (x int)",
            vec![Object::Relation(Name::new("other", "jobs"))],
        ),
        ("CREATE TEMP VIEW v AS SELECT 1", vec![]),
        (
            "CREATE MATERIALIZED VIEW m AS SELECT 1",
            vec![relation("m")],
        ),
        ("CREATE SEQUENCE s", vec![relation("s")]),
        (
            "CREATE TYPE mood AS ENUM ('a')",
            vec![Object::Type(name("mood"))],
        ),
        ("CREATE DOMAIN d AS int", vec![Object::Type(name("d"))]),
        (
            "CREATE FUNCTION f(a int) RETURNS int LANGUAGE sql AS $$ SELECT a $$",
            vec![Object::Function(name("f"))],
        ),
        (
            "CREATE PROCEDURE p() LANGUAGE sql AS $$ $$",
            vec![Object::Function(name("p"))],
        ),
        ("CREATE SCHEMA s", vec![Object::Schema("s".to_owned())]),
        (
            "ALTER TABLE jobs ADD COLUMN y int, ADD CONSTRAINT c CHECK (y > 0)",
            vec![
                column("jobs", "y"),
                Object::Constraint(name("jobs"), "c".to_owned()),
            ],
        ),
        ("CREATE TABLE IF NOT EXISTS jobs (x int)", vec![]),
        ("CREATE OR REPLACE VIEW v AS SELECT 1", vec![]),
        (
            "CREATE OR REPLACE FUNCTION f() RETURNS int LANGUAGE sql AS $$ SELECT 1 $$",
            vec![],
        ),
        ("CREATE SCHEMA IF NOT EXISTS s", vec![]),
        ("ALTER TABLE jobs ADD COLUMN IF NOT EXISTS y int", vec![]),
        ("CREATE INDEX i ON jobs (x)", vec![relation("i")]),
    ];
    for (text, expected) in cases {
        assert_eq!(reading(text).creates, expected, "{text}");
    }
}

// Reading a list of files.

/// Whether the order-free rule refuses a file on its own over a base holding the table `jobs`:
/// it cannot be split, or it holds a code floor narrowing.
fn refused(text: &str) -> bool {
    let files = [(FIRST, text)];
    !read_files(&files).unsplit.is_empty()
        || !code_floor_reading(&[(BASE, "CREATE TABLE jobs (x int);")], &files)
            .narrowings
            .is_empty()
}

#[test]
fn a_narrowing_of_a_base_object_is_found_with_its_file_and_line() {
    let found = code_floor_reading(
        &[(BASE, "CREATE TABLE jobs (x int);")],
        &[(FIRST, "SELECT 1;\n\nALTER TABLE jobs\n  DROP COLUMN x;")],
    );
    assert_eq!(
        found.narrowings,
        [CodeFloorNarrowing {
            file: FIRST.to_owned(),
            line: 3,
            statement: "ALTER TABLE jobs DROP COLUMN x".to_owned(),
            narrowing: Narrowing::Drop,
            object: column("jobs", "x"),
        }]
    );
}

#[test]
fn a_conditional_create_does_not_exempt() {
    let found = code_floor_reading(
        &[],
        &[
            (FIRST, "CREATE TABLE IF NOT EXISTS jobs (x int)"),
            (SECOND, "ALTER TABLE jobs ALTER COLUMN x SET NOT NULL"),
        ],
    );
    assert!(matches!(
        found.narrowings.as_slice(),
        [CodeFloorNarrowing { file, narrowing: Narrowing::SetNotNull, .. }] if file == SECOND
    ));
}

#[test]
fn a_new_not_null_column_without_default_on_a_base_table_is_found() {
    let found = floor_objects(
        "CREATE TABLE jobs (x int);",
        &[(FIRST, "ALTER TABLE jobs ADD COLUMN y int NOT NULL")],
    );
    assert_eq!(
        found,
        [(Narrowing::NotNullColumnWithoutDefault, column("jobs", "y"))]
    );
}

#[test]
fn set_not_null_on_a_column_the_change_adds_is_exempt_only_off_a_base_table() {
    let change = [
        (FIRST, "ALTER TABLE jobs ADD COLUMN y int"),
        (
            SECOND,
            "ALTER TABLE jobs ALTER COLUMN y SET NOT NULL; ALTER TABLE jobs ALTER COLUMN z SET NOT NULL",
        ),
    ];
    let found = code_floor_reading(&[], &change);
    assert_eq!(
        found
            .narrowings
            .iter()
            .map(|floor| floor.object.clone())
            .collect::<Vec<_>>(),
        [column("jobs", "z")]
    );
    assert_eq!(
        floor_objects("CREATE TABLE jobs (x int);", &change),
        [
            (Narrowing::SetNotNull, column("jobs", "y")),
            (Narrowing::SetNotNull, column("jobs", "z")),
        ]
    );
}

#[test]
fn a_rename_does_not_carry_the_exemption() {
    let found = floor_objects(
        "CREATE TABLE jobs (x int);",
        &[(SECOND, "ALTER TABLE jobs RENAME TO tasks; DROP TABLE tasks")],
    );
    assert_eq!(
        found,
        [
            (Narrowing::Rename, relation("jobs")),
            (Narrowing::Drop, relation("tasks")),
        ]
    );
}

#[test]
fn a_constraint_on_a_created_domain_is_exempt() {
    let found = code_floor_reading(
        &[],
        &[
            (FIRST, "CREATE DOMAIN d AS int"),
            (
                SECOND,
                "ALTER DOMAIN d ADD CONSTRAINT p CHECK (VALUE > 0); ALTER DOMAIN d RENAME CONSTRAINT p TO q",
            ),
        ],
    );
    assert!(found.narrowings.is_empty(), "{:?}", found.narrowings);
}

#[test]
fn a_file_that_cannot_be_split_is_reported_and_creates_nothing() {
    let files = [
        (FIRST, "CREATE TABLE jobs (x int); SELECT 'open"),
        (SECOND, "DROP TABLE jobs"),
    ];
    assert_eq!(
        read_files(&files).unsplit,
        [(FIRST.to_owned(), LexError::UnterminatedLiteral { line: 1 })]
    );
    assert!(matches!(
        code_floor_reading(&[], &files).narrowings.as_slice(),
        [CodeFloorNarrowing { file, .. }] if file == SECOND
    ));
}

// Review round 1.

#[test]
fn a_set_default_referential_action_is_not_a_column_default() {
    for action in ["ON DELETE SET DEFAULT", "ON UPDATE SET DEFAULT"] {
        let text = format!("ALTER TABLE jobs ADD COLUMN y int NOT NULL REFERENCES runs {action}");
        assert_eq!(
            narrowings(&text),
            [(Narrowing::NotNullColumnWithoutDefault, column("jobs", "y"))],
            "{text}"
        );
        assert!(refused(&text), "{text}");
    }
    for text in [
        "ALTER TABLE jobs ADD COLUMN y int NOT NULL DEFAULT 0 REFERENCES runs ON DELETE SET DEFAULT",
        "ALTER TABLE jobs ADD COLUMN y int GENERATED BY DEFAULT AS IDENTITY NOT NULL",
    ] {
        assert!(narrowings(text).is_empty(), "{text}");
    }
}

#[test]
fn create_schema_with_a_grant_or_revoke_element_is_a_grant() {
    for text in [
        "CREATE SCHEMA s GRANT SELECT ON TABLE t TO r",
        "CREATE SCHEMA IF NOT EXISTS s AUTHORIZATION r CREATE TABLE t (x int) GRANT ALL ON t TO r",
        "CREATE SCHEMA s REVOKE SELECT ON TABLE t FROM r",
    ] {
        assert_eq!(classify(&one(text)), Kind::GrantOrRevoke, "{text}");
    }
    for text in [
        "CREATE SCHEMA s",
        "CREATE SCHEMA \"grant\" CREATE TABLE t (x int)",
    ] {
        assert_eq!(classify(&one(text)), Kind::Ddl, "{text}");
    }
}

#[test]
fn select_into_creates_a_table_so_it_is_ddl() {
    for text in [
        "SELECT * INTO newt FROM jobs",
        "SELECT x INTO TEMP newt FROM jobs",
        "WITH a AS (SELECT 1) SELECT * INTO newt FROM a",
    ] {
        assert_eq!(classify(&one(text)), Kind::Ddl, "{text}");
    }
    for text in [
        "WITH a AS (SELECT 1) INSERT INTO t SELECT * FROM a",
        "WITH a AS (SELECT 1) MERGE INTO t USING a ON true WHEN MATCHED THEN DELETE",
        "SELECT 'INTO' FROM jobs",
    ] {
        assert_eq!(classify(&one(text)), Kind::Data, "{text}");
    }
}

#[test]
fn routines_aggregates_and_foreign_tables_are_read() {
    use Narrowing::*;
    let function = |name: &str| Object::Function(Name::unqualified(name));
    let cases: Vec<(&str, Vec<(Narrowing, Object)>)> = vec![
        ("DROP ROUTINE f", vec![(Drop, function("f"))]),
        (
            "DROP ROUTINE IF EXISTS f(int), g",
            vec![(Drop, function("f")), (Drop, function("g"))],
        ),
        (
            "ALTER ROUTINE f(int) RENAME TO g",
            vec![(Rename, function("f"))],
        ),
        (
            "ALTER ROUTINE f SET SCHEMA other",
            vec![(SetSchema, function("f"))],
        ),
        ("DROP AGGREGATE total(int)", vec![(Drop, function("total"))]),
        (
            "ALTER AGGREGATE total(*) RENAME TO sum_all",
            vec![(Rename, function("total"))],
        ),
        (
            "ALTER AGGREGATE total(int) SET SCHEMA other",
            vec![(SetSchema, function("total"))],
        ),
        ("DROP FOREIGN TABLE f", vec![(Drop, relation("f"))]),
        (
            "DROP FOREIGN TABLE IF EXISTS f, g",
            vec![(Drop, relation("f")), (Drop, relation("g"))],
        ),
        (
            "ALTER FOREIGN TABLE f DROP COLUMN x",
            vec![(Drop, column("f", "x"))],
        ),
        (
            "ALTER FOREIGN TABLE IF EXISTS ONLY f RENAME TO g",
            vec![(Rename, relation("f"))],
        ),
        (
            "ALTER FOREIGN TABLE f ALTER COLUMN x TYPE text",
            vec![(ColumnType, column("f", "x"))],
        ),
        (
            "ALTER FOREIGN TABLE f ALTER x SET NOT NULL",
            vec![(SetNotNull, column("f", "x"))],
        ),
    ];
    for (text, expected) in cases {
        assert_eq!(narrowings(text), expected, "{text}");
    }
    for text in [
        "DROP FOREIGN DATA WRAPPER w",
        "ALTER ROUTINE f(int) IMMUTABLE",
        "ALTER FOREIGN TABLE f ADD COLUMN y int",
    ] {
        assert!(narrowings(text).is_empty(), "{text}");
    }
    assert_eq!(
        reading("CREATE FOREIGN TABLE f (x int) SERVER s").creates,
        [relation("f")]
    );
    assert_eq!(
        reading("CREATE AGGREGATE total(int) (SFUNC = int4pl, STYPE = int)").creates,
        [function("total")]
    );
    assert!(!refused(
        "CREATE FOREIGN TABLE f (x int) SERVER s; DROP FOREIGN TABLE f"
    ));
}

#[test]
fn a_semicolon_inside_parentheses_is_refused() {
    assert_eq!(
        lex_error(
            "SELECT 1;\nCREATE RULE r AS ON INSERT TO t DO ALSO (DELETE FROM u;\nDROP TABLE v)"
        ),
        LexError::SemicolonInParentheses { line: 2 }
    );
    let unsplit = read_files(&[(
        FIRST,
        "CREATE RULE r AS ON INSERT TO t DO ALSO (DELETE FROM u; DROP TABLE v)",
    )])
    .unsplit;
    assert!(matches!(
        unsplit.as_slice(),
        [(_, LexError::SemicolonInParentheses { .. })]
    ));
    assert_eq!(
        statements("CREATE TABLE a (x text DEFAULT ';'); SELECT (1)").len(),
        2
    );
}

#[test]
fn whitespace_and_identifier_characters_are_postgres_classes() {
    for text in [
        "SELECT x\u{2022}e'\\'; DROP TABLE jobs; --'",
        "SELECT \u{a0}e'\\'; DROP TABLE jobs; --'",
    ] {
        let all = statements(text);
        assert_eq!(all.len(), 2, "{text}");
        assert_eq!(
            narrowings(&all[1].text),
            [(Narrowing::Drop, relation("jobs"))],
            "{text}"
        );
    }
    assert_eq!(
        one("SELECT x\u{2022}e FROM \u{e9}t\u{e9}").tokens,
        [
            Token::Word("select".to_owned()),
            Token::Word("x\u{2022}e".to_owned()),
            Token::Word("from".to_owned()),
            Token::Word("\u{e9}t\u{e9}".to_owned()),
        ]
    );
    assert_eq!(
        one("SELECT\x0b1\x0c,\u{2003}2").tokens,
        [
            Token::Word("select".to_owned()),
            Token::Word("1".to_owned()),
            Token::Symbol(','),
            Token::Word("\u{2003}2".to_owned()),
        ]
    );
    assert_eq!(
        one("DO $\u{e9}t\u{e9}1$ ; $\u{e9}t\u{e9}1$").tokens,
        [Token::Word("do".to_owned()), Token::DollarBody]
    );
}

#[test]
fn naming_standard_conforming_strings_is_refused() {
    for text in [
        "SET standard_conforming_strings = off",
        "SET SESSION standard_conforming_strings TO off",
        "SET LOCAL \"Standard_Conforming_Strings\" = off",
        "RESET standard_conforming_strings",
        "ALTER DATABASE d SET STANDARD_CONFORMING_STRINGS = off",
    ] {
        assert_eq!(
            lex_error(&format!(
                "SELECT 1;\n{text}; SELECT '\\'; DROP TABLE jobs; --'"
            )),
            LexError::SessionSetting { line: 2 },
            "{text}"
        );
    }
    assert!(split("SELECT 'standard_conforming_strings'").is_ok());
}

#[test]
fn naming_set_config_or_pg_settings_is_refused() {
    for text in [
        "SELECT set_config('standard_conforming_strings', 'off', false)",
        "SELECT pg_catalog.SET_CONFIG('x', 'y', true)",
        "UPDATE pg_settings SET setting = 'off' WHERE name = 'standard_conforming_strings'",
    ] {
        assert_eq!(
            lex_error(&format!("SELECT 1;\n{text};")),
            LexError::SessionSetting { line: 2 },
            "{text}"
        );
    }
    for text in [
        "SELECT U&\"set\\005fconfig\"('standard_conforming_strings','off',false); SELECT '\\'; SELECT $$'; DROP TABLE jobs; SELECT $$",
        "SET U&\"standard\\005fconforming\\005fstrings\" TO off",
        "UPDATE U&\"pg\\005Fsettings\" SET setting = 'off'",
        "UPDATE U&\"pg!005Fsettings\" /* c */ UESCAPE '!' SET setting = 'off'",
    ] {
        assert_eq!(
            lex_error(&format!("SELECT 1;\n{text};")),
            LexError::UnicodeEscapes { line: 2 },
            "{text}"
        );
    }
    let plain = statements("SELECT U&\"a\" FROM t; SELECT U&\"b\" uescaped");
    assert_eq!(plain[1].tokens[1], Token::Quoted("b".to_owned()));
}

#[test]
fn a_select_with_any_into_is_ddl() {
    for text in [
        "SELECT 1 AS insert INTO newtab",
        "SELECT x insert INTO newtab FROM foo",
        "WITH a AS (SELECT 1) SELECT 1 AS merge INTO t FROM a",
        "WITH a AS (SELECT 1) SELECT (1) insert INTO t FROM a",
        "WITH a AS (SELECT x insert INTO t FROM u) SELECT 1",
        "WITH RECURSIVE a(n) AS (SELECT 1) SEARCH DEPTH FIRST BY n SET o SELECT count(*) insert INTO newt FROM a",
        "WITH RECURSIVE a(n) AS (SELECT 1) SEARCH DEPTH FIRST BY n SET o SELECT (n) merge INTO newt FROM a",
        "WITH RECURSIVE a(insert) AS (SELECT 1) CYCLE insert SET c USING p SELECT DISTINCT ON (insert) insert INTO newt FROM a",
        "WITH RECURSIVE a(n) AS (SELECT 1) CYCLE n SET c USING p INSERT INTO t SELECT n FROM a",
    ] {
        assert_eq!(classify(&one(text)), Kind::Ddl, "{text}");
    }
    for text in [
        "WITH a AS (INSERT INTO t VALUES (1) RETURNING x) SELECT * FROM a",
        "WITH a(x) AS NOT MATERIALIZED (SELECT 1), b AS (SELECT 2) INSERT INTO t SELECT x FROM a",
    ] {
        assert_eq!(classify(&one(text)), Kind::Data, "{text}");
    }
}

#[test]
fn role_statements_are_grants() {
    for text in [
        "CREATE ROLE r IN ROLE admin",
        "CREATE ROLE r",
        "CREATE USER u",
        "CREATE GROUP g USER u",
        "ALTER GROUP g ADD USER u",
        "ALTER GROUP \"G\" DROP USER u, v",
    ] {
        assert_eq!(classify(&one(text)), Kind::GrantOrRevoke, "{text}");
    }
    assert_eq!(classify(&one("ALTER GROUP g RENAME TO h")), Kind::Ddl);
}

#[test]
fn a_number_ends_before_a_dollar() {
    let all = statements("SELECT 1$$ $$; DROP TABLE jobs; -- $$");
    assert_eq!(all.len(), 2);
    assert_eq!(
        all[0].tokens,
        [
            Token::Word("select".to_owned()),
            Token::Word("1".to_owned()),
            Token::DollarBody,
        ]
    );
    assert_eq!(
        narrowings(&all[1].text),
        [(Narrowing::Drop, relation("jobs"))]
    );
    assert_eq!(one("SELECT a$1").tokens[1], Token::Word("a$1".to_owned()));
}

#[test]
fn drops_that_reach_unnamed_objects_are_narrowings() {
    use Narrowing::*;
    let extension = |name: &str| Object::Extension(name.to_owned());
    let dependants = |drop: &str| Object::Dependants(drop.to_owned());
    let cases: Vec<(&str, Vec<(Narrowing, Object)>)> = vec![
        (
            "DROP EXTENSION pgcrypto",
            vec![(Drop, extension("pgcrypto"))],
        ),
        (
            "DROP EXTENSION IF EXISTS a, b CASCADE",
            vec![
                (Drop, extension("a")),
                (Drop, extension("b")),
                (Drop, dependants("DROP EXTENSION CASCADE")),
            ],
        ),
        (
            "ALTER EXTENSION pgcrypto SET SCHEMA other",
            vec![(SetSchema, extension("pgcrypto"))],
        ),
        ("DROP OWNED BY app", vec![(Drop, dependants("DROP OWNED"))]),
        (
            "DROP SERVER s CASCADE",
            vec![(Drop, dependants("DROP SERVER"))],
        ),
        (
            "DROP TEXT SEARCH CONFIGURATION c CASCADE",
            vec![(Drop, dependants("DROP TEXT"))],
        ),
    ];
    for (text, expected) in cases {
        assert_eq!(narrowings(text), expected, "{text}");
    }
    assert!(narrowings("DROP SERVER s").is_empty());
    assert!(narrowings("ALTER EXTENSION pgcrypto UPDATE").is_empty());
    assert_eq!(
        reading("CREATE EXTENSION pgcrypto SCHEMA s").creates,
        [extension("pgcrypto")]
    );
    assert!(
        reading("CREATE EXTENSION IF NOT EXISTS pgcrypto")
            .creates
            .is_empty()
    );
    assert!(
        code_floor_reading(
            &[],
            &[
                (FIRST, "CREATE EXTENSION pgcrypto"),
                (
                    SECOND,
                    "ALTER EXTENSION pgcrypto SET SCHEMA s; DROP EXTENSION pgcrypto"
                ),
            ]
        )
        .narrowings
        .is_empty()
    );
    let found = code_floor_reading(
        &[],
        &[(
            FIRST,
            "CREATE SERVER s FOREIGN DATA WRAPPER w; DROP OWNED BY app; DROP SERVER s CASCADE",
        )],
    )
    .narrowings;
    assert_eq!(found.len(), 2);
    assert_eq!(
        found[0].object.to_string(),
        "the objects DROP OWNED reaches"
    );
}

#[test]
fn forms_that_could_hide_a_narrowing_are_refused() {
    for text in [
        "SELECT 1; -- note\rDROP TABLE jobs;\nSELECT 2",
        "-- only a comment\rALTER TABLE jobs ALTER email SET NOT NULL",
        "SET client_encoding = 'SJIS'",
        "SET NAMES 'SJIS'",
        "SET search_path TO scratch; CREATE TABLE jobs (id int); RESET search_path; DROP TABLE jobs",
        "SET SCHEMA 'scratch'",
        "RESET ALL",
        "DISCARD ALL",
        "ALTER INDEX jobs RENAME TO jobs_old",
        "ALTER INDEX IF EXISTS mintswarm.jobs RENAME TO jobs_old",
        "CREATE TEMP TABLE jobs (id int); DROP TABLE mintswarm.jobs",
        "CREATE TEMPORARY TABLE jobs (id int); DROP TABLE jobs; DROP TABLE jobs",
        "ALTER TABLE jobs ADD COLUMN flag boolean NOT NULL DEFAULT NULL",
        "ALTER TABLE jobs ADD CONSTRAINT nn NOT NULL email",
        "ALTER TABLE jobs ADD NOT NULL email",
        "UPDATE pg_catalog.pg_attribute SET attnotnull = true WHERE attname = 'email'",
    ] {
        assert!(refused(text), "{text}");
    }
    let accepted = "CREATE INDEX i ON jobs (x); ALTER INDEX i RENAME TO j; SET LOCAL lock_timeout = 0; CREATE FUNCTION f() RETURNS int SET search_path = x AS $$ SELECT 1 $$";
    assert!(!refused(accepted));
    let lone_cr = statements("SELECT 1; -- c\rSELECT 2;\r\nSELECT 3");
    assert_eq!(lone_cr[2].line, 3);
    let catalog = one("UPDATE pg_attribute SET attnotnull = true");
    assert_eq!(classify(&catalog), Kind::Ddl);
}

#[test]
fn catalog_writes_and_temporary_names_in_any_form_are_refused() {
    for text in [
        "EXPLAIN ANALYZE UPDATE pg_attribute SET attnotnull = true WHERE attname = 'email'",
        "EXPLAIN (ANALYZE) DELETE FROM pg_constraint WHERE conname = 'x'",
        "PREPARE p AS UPDATE pg_attribute SET attnotnull = true; EXECUTE p",
        "CREATE RULE r AS ON INSERT TO t DO ALSO UPDATE pg_attribute SET attnotnull = true; INSERT INTO t VALUES (1)",
        "CREATE VIEW v AS SELECT * FROM pg_attribute; UPDATE v SET attnotnull = true WHERE attname = 'email'",
        "CREATE TABLE pg_temp.t (id int); CREATE VIEW v AS SELECT * FROM t; ALTER VIEW mintswarm.v RENAME TO w",
        "SELECT 1 AS id INTO TEMP t; CREATE VIEW v AS SELECT * FROM t; ALTER VIEW mintswarm.v RENAME TO w",
        "CREATE TABLE \"pg_temp\".t (id int); CREATE VIEW v AS SELECT * FROM t; ALTER VIEW mintswarm.v RENAME TO w",
    ] {
        assert!(refused(text), "{text}");
    }
    let explain = one("EXPLAIN ANALYZE UPDATE pg_attribute SET attnotnull = true");
    assert_eq!(classify(&explain), Kind::Ddl);
    for text in [
        "CREATE EXTENSION pg_trgm",
        "CREATE EXTENSION IF NOT EXISTS pg_stat_statements; SELECT * FROM pg_class",
        "CREATE VIEW v AS SELECT 1; ALTER VIEW v RENAME TO w",
    ] {
        assert!(!refused(text), "{text}");
    }
}

// Added enum values.

#[test]
fn add_value_records_the_type_and_a_plain_value() {
    for (text, expected) in [
        ("ALTER TYPE mood ADD VALUE 'x'", name("mood")),
        (
            "ALTER TYPE other.mood ADD VALUE 'x'",
            Name::new("other", "mood"),
        ),
        ("ALTER TYPE Mood ADD VALUE IF NOT EXISTS 'x'", name("mood")),
        ("ALTER TYPE \"Mood\" ADD VALUE 'x' AFTER 'y'", name("Mood")),
        ("ALTER TYPE mood ADD VALUE 'x' BEFORE 'y'", name("mood")),
    ] {
        let reading = reading(text);
        assert_eq!(
            reading.enum_values,
            [(expected, Some("x".to_owned()))],
            "{text}"
        );
        assert!(reading.narrowings.is_empty(), "{text}");
        assert!(reading.creates.is_empty(), "{text}");
    }
}

#[test]
fn an_unreadable_added_value_is_none() {
    for text in [
        "ALTER TYPE mood ADD VALUE E'x'",
        "ALTER TYPE mood ADD VALUE U&'x'",
        "ALTER TYPE mood ADD VALUE $$x$$",
        "ALTER TYPE mood ADD VALUE 'a'\n'b'",
    ] {
        assert_eq!(
            reading(text).enum_values,
            [(name("mood"), None)],
            "{text:?}"
        );
    }
}

#[test]
fn rename_value_is_a_narrowing_and_adds_no_value() {
    let reading = reading("ALTER TYPE mood RENAME VALUE 'sad' TO 'blue'");
    assert_eq!(
        reading.narrowings,
        [(Narrowing::EnumValueRename, Object::Type(name("mood")))]
    );
    assert!(reading.enum_values.is_empty());
}

// What a statement brings into being, read to fail closed for the base side.

fn relation_in(schema: &str, relation: &str) -> Object {
    Object::Relation(Name::new(schema, relation))
}

#[test]
fn brings_holds_what_conditional_replacing_and_temporary_flagged_creates_name() {
    for (text, brought) in [
        (
            "CREATE OR REPLACE FUNCTION f() RETURNS int LANGUAGE sql AS $$ SELECT 1 $$",
            Object::Function(name("f")),
        ),
        ("CREATE TABLE IF NOT EXISTS t (id int)", relation("t")),
        (
            "CREATE INDEX IF NOT EXISTS t_id ON t (id)",
            relation("t_id"),
        ),
        (
            "ALTER TABLE t ADD COLUMN IF NOT EXISTS c int",
            column("t", "c"),
        ),
        ("CREATE TABLE t (temp int)", relation("t")),
    ] {
        let reading = reading(text);
        assert!(
            reading.brings.contains(&brought),
            "{text}: {:?}",
            reading.brings
        );
        assert!(reading.creates.is_empty(), "{text}: {:?}", reading.creates);
        assert!(!reading.brings_unnamed, "{text}");
    }
}

#[test]
fn brings_holds_the_new_name_of_a_rename_or_move() {
    for (text, brought) in [
        ("ALTER TABLE t RENAME TO u", relation("u")),
        ("ALTER TABLE t RENAME COLUMN a TO b", column("t", "b")),
        ("ALTER TABLE t RENAME a TO b", column("t", "b")),
        (
            "ALTER FUNCTION f(int) RENAME TO g",
            Object::Function(name("g")),
        ),
        (
            "ALTER FUNCTION f(int) SET SCHEMA other",
            Object::Function(Name::new("other", "f")),
        ),
        ("ALTER TABLE t SET SCHEMA other", relation_in("other", "t")),
        ("ALTER INDEX i RENAME TO j", relation("j")),
        (
            "ALTER TYPE mood RENAME TO feeling",
            Object::Type(name("feeling")),
        ),
        (
            "ALTER DOMAIN d SET SCHEMA other",
            Object::Type(Name::new("other", "d")),
        ),
        (
            "ALTER DOMAIN d RENAME CONSTRAINT a TO b",
            Object::Constraint(name("d"), "b".to_owned()),
        ),
    ] {
        let reading = reading(text);
        assert_eq!(reading.brings, [brought], "{text}");
        assert!(reading.creates.is_empty(), "{text}");
        assert!(!reading.brings_unnamed, "{text}");
    }
}

#[test]
fn brings_holds_the_index_of_a_renamed_table_constraint() {
    let text = "ALTER TABLE t RENAME CONSTRAINT a TO b";
    let reading = reading(text);
    assert_eq!(
        reading.brings,
        [relation("b"), Object::Constraint(name("t"), "b".to_owned())],
        "{text}"
    );
    assert!(reading.creates.is_empty(), "{text}");
    assert!(!reading.brings_unnamed, "{text}");
}

#[test]
fn brings_holds_the_relations_postgres_names_implicitly() {
    for (text, creates, brought) in [
        (
            "CREATE TABLE runs (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, code text UNIQUE, n serial)",
            vec![relation("runs")],
            vec!["runs_id_seq", "runs_pkey", "runs_code_key", "runs_n_seq"],
        ),
        (
            "CREATE TABLE p (a int, b int, PRIMARY KEY (a, b), UNIQUE (b, a))",
            vec![relation("p")],
            vec!["p_pkey", "p_b_a_key"],
        ),
        (
            "CREATE TABLE q (id int CONSTRAINT q_id_unique UNIQUE, k int, CONSTRAINT q_main PRIMARY KEY (k))",
            vec![relation("q")],
            vec!["q_id_unique", "q_id_key", "q_main", "q_pkey"],
        ),
        (
            "CREATE TABLE s (id bigint GENERATED BY DEFAULT AS IDENTITY (SEQUENCE NAME s_ids))",
            vec![relation("s")],
            vec!["s_ids", "s_id_seq"],
        ),
        (
            "ALTER TABLE run_revisions ADD CONSTRAINT run_revisions_pkey PRIMARY KEY (revision_id)",
            vec![Object::Constraint(
                name("run_revisions"),
                "run_revisions_pkey".to_owned(),
            )],
            vec!["run_revisions_pkey"],
        ),
        (
            "ALTER TABLE t ADD COLUMN c bigserial UNIQUE",
            vec![column("t", "c")],
            vec!["t_c_seq", "t_c_key"],
        ),
        (
            "ALTER TABLE t ALTER COLUMN c ADD GENERATED ALWAYS AS IDENTITY",
            vec![],
            vec!["t_c_seq"],
        ),
    ] {
        let reading = reading(text);
        assert_eq!(reading.creates, creates, "{text}");
        for relation_name in brought {
            assert!(
                reading.brings.contains(&relation(relation_name)),
                "{text}: {relation_name} in {:?}",
                reading.brings
            );
        }
        assert!(!reading.brings_unnamed, "{text}");
    }
}

#[test]
fn the_implicit_relations_of_a_qualified_table_are_in_its_schema() {
    let reading = reading(
        "CREATE TABLE other.runs (id bigserial PRIMARY KEY, code text UNIQUE, \
         n int GENERATED ALWAYS AS IDENTITY (SEQUENCE NAME n_ids))",
    );
    assert_eq!(reading.creates, [relation_in("other", "runs")]);
    for relation_name in [
        "runs_id_seq",
        "runs_pkey",
        "runs_code_key",
        "runs_n_seq",
        "n_ids",
    ] {
        assert!(
            reading
                .brings
                .contains(&relation_in("other", relation_name)),
            "{relation_name} in {:?}",
            reading.brings
        );
    }
}

#[test]
fn forms_that_bring_objects_they_do_not_name_are_marked() {
    for text in [
        "ALTER SCHEMA s RENAME TO s2",
        "ALTER EXTENSION e SET SCHEMA s",
        "CREATE SCHEMA s CREATE TABLE t (id int)",
        "SELECT 1 AS id INTO t",
        "CREATE INDEX ON t (id)",
        "CREATE TABLE t2 (LIKE t INCLUDING ALL)",
        "CREATE TABLE t_p PARTITION OF t FOR VALUES IN (1)",
        "CREATE TABLE t (id int, EXCLUDE USING gist (id WITH =))",
        "ALTER TABLE t ADD EXCLUDE USING gist (id WITH =)",
        "ALTER TABLE t ATTACH PARTITION t_p FOR VALUES IN (1)",
    ] {
        assert!(reading(text).brings_unnamed, "{text}");
    }
    for text in [
        "DO $$ BEGIN IF NOT EXISTS (SELECT 1 FROM pg_roles) THEN RAISE EXCEPTION 'x'; END IF; END $$",
        "CREATE TABLE t (id int, CONSTRAINT t_no_overlap EXCLUDE USING gist (id WITH =))",
        "CREATE SCHEMA IF NOT EXISTS s",
        "CREATE SCHEMA s AUTHORIZATION owner",
        "CREATE INDEX t_id ON t (id)",
        "SELECT 1",
    ] {
        assert!(!reading(text).brings_unnamed, "{text}");
    }
}

// The code floor narrowing detector.

const BASE: &str = "mintswarm/migrations/20250101000000_base.up.sql";

fn floors(base: &str, change: &[(&str, &str)]) -> Vec<CodeFloorNarrowing> {
    code_floor_reading(&[(BASE, base)], change).narrowings
}

fn floor_objects(base: &str, change: &[(&str, &str)]) -> Vec<(Narrowing, Object)> {
    floors(base, change)
        .into_iter()
        .map(|floor| (floor.narrowing, floor.object))
        .collect()
}

#[test]
fn a_narrowing_of_a_base_table_is_a_code_floor_narrowing() {
    assert_eq!(
        floors(
            "CREATE TABLE t (id int);",
            &[(SECOND, "SELECT 1;\nALTER TABLE t DROP COLUMN id;")]
        ),
        [CodeFloorNarrowing {
            file: SECOND.to_owned(),
            line: 2,
            statement: "ALTER TABLE t DROP COLUMN id".to_owned(),
            narrowing: Narrowing::Drop,
            object: column("t", "id"),
        }]
    );
}

#[test]
fn a_narrowing_of_a_table_the_change_creates_is_exempt_in_either_order() {
    let create = "CREATE TABLE u (id int);";
    let narrow = "CREATE UNIQUE INDEX u_id ON u (id);";
    let base = "CREATE TABLE t (id int);";
    assert!(floors(base, &[(SECOND, create), (THIRD, narrow)]).is_empty());
    assert!(floors(base, &[(SECOND, narrow), (THIRD, create)]).is_empty());
    assert!(floors(base, &[(SECOND, &format!("{narrow}\n{create}"))]).is_empty());
}

#[test]
fn a_base_table_dropped_and_created_again_is_still_a_code_floor_narrowing() {
    let found = floor_objects(
        "CREATE TABLE t (id int);",
        &[(
            SECOND,
            "DROP TABLE t; CREATE TABLE t (id int); CREATE UNIQUE INDEX t_id ON t (id);",
        )],
    );
    assert_eq!(
        found,
        [
            (Narrowing::Drop, relation("t")),
            (Narrowing::UniqueIndex, relation("t")),
        ]
    );
}

#[test]
fn a_renamed_base_table_dropped_and_created_again_is_a_code_floor_narrowing() {
    let found = floor_objects(
        "CREATE TABLE t_old (id int); ALTER TABLE t_old RENAME TO t_new;",
        &[(SECOND, "DROP TABLE t_new; CREATE TABLE t_new (id int);")],
    );
    assert_eq!(found, [(Narrowing::Drop, relation("t_new"))]);
}

#[test]
fn a_replaced_base_function_dropped_and_created_again_is_a_code_floor_narrowing() {
    let found = floor_objects(
        "CREATE OR REPLACE FUNCTION f() RETURNS int LANGUAGE sql AS $$ SELECT 1 $$;",
        &[(
            SECOND,
            "DROP FUNCTION f(); CREATE FUNCTION f() RETURNS int LANGUAGE sql AS $$ SELECT 2 $$;",
        )],
    );
    assert_eq!(found, [(Narrowing::Drop, Object::Function(name("f")))]);
}

const RUNS: &str =
    "CREATE TABLE runs (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, name text);";

#[test]
fn a_base_identity_sequence_is_a_code_floor_narrowing() {
    let found = floor_objects(
        RUNS,
        &[
            (
                SECOND,
                "ALTER SEQUENCE runs_id_seq RENAME TO runs_id_seq_old;",
            ),
            (THIRD, "CREATE SEQUENCE runs_id_seq;"),
        ],
    );
    assert_eq!(found, [(Narrowing::Rename, relation("runs_id_seq"))]);
}

#[test]
fn a_base_primary_key_index_is_a_code_floor_narrowing() {
    let found = floor_objects(
        RUNS,
        &[(
            SECOND,
            "ALTER INDEX runs_pkey RENAME TO runs_pkey_old;\nCREATE UNIQUE INDEX runs_pkey ON runs (id);",
        )],
    );
    assert!(
        found.contains(&(Narrowing::Rename, relation("runs_pkey"))),
        "{found:?}"
    );
}

#[test]
fn the_index_of_a_renamed_base_constraint_is_a_code_floor_narrowing() {
    let found = floor_objects(
        "CREATE TABLE runs (code text UNIQUE);\nALTER TABLE runs RENAME CONSTRAINT runs_code_key TO runs_code_uq;",
        &[
            (SECOND, "ALTER INDEX runs_code_uq RENAME TO x;"),
            (THIRD, "CREATE SEQUENCE runs_code_uq;"),
        ],
    );
    assert_eq!(found, [(Narrowing::Rename, relation("runs_code_uq"))]);
}

#[test]
fn a_base_schema_rename_leaves_nothing_exempt() {
    let change = [(SECOND, "CREATE TABLE u (id int); DROP TABLE u;")];
    assert!(floors("CREATE TABLE t (id int);", &change).is_empty());
    assert_eq!(
        floor_objects("ALTER SCHEMA s RENAME TO s2;", &change),
        [(Narrowing::Drop, relation("u"))]
    );
}

#[test]
fn a_temporary_statement_anywhere_in_the_change_leaves_nothing_exempt() {
    let found = floor_objects(
        "CREATE TABLE t (id int);",
        &[
            (SECOND, "CREATE TABLE u (id int); DROP TABLE u;"),
            (THIRD, "CREATE TEMP TABLE x (id int);"),
        ],
    );
    assert_eq!(found, [(Narrowing::Drop, relation("u"))]);
}

#[test]
fn a_column_the_change_adds_is_exempt_only_on_a_table_the_change_creates() {
    let base = "CREATE TABLE t (id int);";
    assert_eq!(
        floor_objects(
            base,
            &[(
                SECOND,
                "ALTER TABLE t ADD COLUMN c int; ALTER TABLE t DROP COLUMN c;"
            )]
        ),
        [(Narrowing::Drop, column("t", "c"))]
    );
    assert!(
        floors(
            base,
            &[(
                SECOND,
                "CREATE TABLE u (id int); ALTER TABLE u ADD COLUMN c int; ALTER TABLE u DROP COLUMN c;"
            )]
        )
        .is_empty()
    );
}

#[test]
fn an_unsplittable_base_file_leaves_nothing_exempt() {
    let found = floor_objects(
        "SELECT 'open",
        &[(SECOND, "CREATE TABLE u (id int); DROP TABLE u;")],
    );
    assert_eq!(found, [(Narrowing::Drop, relation("u"))]);
}

#[test]
fn drop_owned_is_always_a_code_floor_narrowing() {
    let found = floor_objects(
        "CREATE TABLE t (id int);",
        &[(SECOND, "DROP OWNED BY someone;")],
    );
    assert_eq!(
        found,
        [(Narrowing::Drop, Object::Dependants("DROP OWNED".to_owned()))]
    );
}

// Reading a list of files, the pending places and stored names.

#[test]
fn read_files_keeps_list_and_statement_order_and_reports_an_unsplit_file() {
    let reading = read_files(&[
        (FIRST, "CREATE TABLE a (id int);\nDROP TABLE a;"),
        (SECOND, "SELECT 'open"),
        (THIRD, "SELECT 1;\n\nCREATE TABLE b (id int);"),
    ]);
    let read: Vec<(&str, usize, &str)> = reading
        .statements
        .iter()
        .map(|read| {
            (
                read.file.as_str(),
                read.statement.line,
                read.statement.text.as_str(),
            )
        })
        .collect();
    assert_eq!(
        read,
        [
            (FIRST, 1, "CREATE TABLE a (id int)"),
            (FIRST, 2, "DROP TABLE a"),
            (THIRD, 1, "SELECT 1"),
            (THIRD, 3, "CREATE TABLE b (id int)"),
        ]
    );
    assert_eq!(
        reading.statements[1].reading.narrowings,
        [(Narrowing::Drop, relation("a"))]
    );
    assert_eq!(
        reading.unsplit,
        [(SECOND.to_owned(), lex_error("SELECT 'open"))]
    );
}

#[test]
fn stored_cuts_a_name_to_63_bytes_on_a_character_boundary() {
    let whole = "a".repeat(63);
    assert_eq!(stored(&whole), whole);
    let long = "b".repeat(64);
    assert_eq!(stored(&long), "b".repeat(63));
    let crossing = format!("{}é", "c".repeat(62));
    assert_eq!(crossing.len(), 64);
    assert_eq!(stored(&crossing), "c".repeat(62));
}

#[test]
fn object_stored_cuts_every_schema_and_name() {
    let long = "l".repeat(70);
    let cut = "l".repeat(63);
    assert_eq!(
        Object::Relation(Name::new(&long, &long)).stored(),
        Object::Relation(Name::new(&cut, &cut))
    );
    assert_eq!(
        Object::Column(Name::new(&long, &long), long.clone()).stored(),
        Object::Column(Name::new(&cut, &cut), cut.clone())
    );
    let dependants = Object::Dependants(format!("DROP {long}"));
    assert_eq!(dependants.stored(), dependants);
}

fn places(texts: &[&str]) -> Places {
    let files: Vec<(&str, &str)> = texts.iter().map(|text| (FIRST, *text)).collect();
    pending_places(&read_files(&files))
}

#[test]
fn existed_by_reading_holds_what_a_statement_brings_without_creating() {
    let places = places(&[
        "ALTER TABLE t RENAME TO u;",
        "CREATE TABLE IF NOT EXISTS v (id int);",
        "CREATE TABLE w (id int);",
    ]);
    assert!(places.existed_by_reading(&relation("u")));
    assert!(places.existed_by_reading(&relation("v")));
    assert!(places.existed_by_reading(&column("u", "id")));
    assert!(!places.existed_by_reading(&relation("w")));
    assert!(!places.existed_by_reading(&relation("t")));
}

#[test]
fn after_an_unnamed_bringing_every_object_no_statement_creates_existed() {
    let moved = places(&["ALTER SCHEMA other RENAME TO moved;"]);
    assert!(moved.existed_by_reading(&relation_in("moved", "t")));
    let created = places(&[
        "ALTER SCHEMA other RENAME TO moved;",
        "CREATE TABLE moved.n (id int);",
    ]);
    assert!(created.existed_by_reading(&relation_in("moved", "t")));
    assert!(!created.existed_by_reading(&relation_in("moved", "n")));
}

#[test]
fn two_long_names_sharing_63_bytes_are_one_stored_object() {
    let prefix = "n".repeat(63);
    let a = format!("{prefix}_aaaaaa");
    let b = format!("{prefix}_bbbbbb");
    assert_eq!(a.len(), 70);
    let places = places(&[&format!("ALTER TABLE t RENAME TO {a};")]);
    assert!(places.existed_by_reading(&relation(&b)));
}

#[test]
fn covers_follows_the_holder_rule() {
    let set: std::collections::BTreeSet<Object> = [relation("t"), Object::Type(name("d"))]
        .into_iter()
        .collect();
    assert!(covers(&set, &relation("t")));
    assert!(covers(&set, &column("t", "c")));
    assert!(covers(&set, &Object::Constraint(name("t"), "k".to_owned())));
    assert!(covers(&set, &Object::Constraint(name("d"), "k".to_owned())));
    assert!(!covers(&set, &relation("u")));
    assert!(!covers(&set, &column("u", "c")));
    assert!(!covers(&set, &Object::Type(name("t"))));
}

#[test]
fn a_classed_cascade_drop_narrows_what_it_reaches() {
    use Narrowing::*;
    let dependants = |drop: &str| Object::Dependants(drop.to_owned());
    assert_eq!(
        narrowings("DROP SCHEMA s CASCADE"),
        [
            (Drop, Object::Schema("s".to_owned())),
            (Drop, dependants("DROP SCHEMA CASCADE")),
        ]
    );
    assert_eq!(
        narrowings("DROP TYPE d CASCADE"),
        [
            (Drop, Object::Type(name("d"))),
            (Drop, dependants("DROP TYPE CASCADE")),
        ]
    );
    assert_eq!(
        narrowings("DROP SCHEMA s"),
        [(Drop, Object::Schema("s".to_owned()))]
    );
    // A schema the change creates and drops with CASCADE is still a code floor narrowing: the
    // cascade may reach a base table the change moved into it.
    let found = floor_objects(
        "CREATE TABLE t (id int);",
        &[(
            SECOND,
            "CREATE SCHEMA s; ALTER TABLE t SET SCHEMA s; DROP SCHEMA s CASCADE;",
        )],
    );
    assert!(
        found.contains(&(Drop, dependants("DROP SCHEMA CASCADE"))),
        "{found:?}"
    );
    assert!(
        !found.contains(&(Drop, Object::Schema("s".to_owned()))),
        "{found:?}"
    );
}
