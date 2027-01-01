//! The static check of a branch's migration tree against the tree at its merge base, before
//! anything runs on a database.
//!
//! [`check_against_base`] takes both trees as `(path relative to the tree root, bytes)` pairs.
//! Files present at the base are append-only: each must be on the branch with the same bytes,
//! up and down files alike, and no rename is allowed. The branch tree gets the full
//! [`validate`], and its pending migrations, with the base's migrations as the applied set, are
//! put in the order [`plan`] gives. The interim narrowing rule runs over the pending up files in
//! that order, no file may hold a grant or revoke, and the irreversible-enum header must name a
//! value its file adds. The code floor rules run over the same pending up files with the base's
//! up files: each code floor narrowing needs a code-floor header on its file, and a new up file
//! with the header must hold a code floor narrowing. The check validates only the header's
//! presence and form, and resolves nothing.

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fmt;

use super::ledger::{Drift, lines, plan, recorded};
use super::narrowing::{self, CodeFloorNarrowing, Notice, Refusal, read};
use super::sql::{Kind, LexError, Statement, Token, classify, split, word_at};
use super::tree::{IrreversibleEnum, Migration, TreeError, validate};

/// What the check found on a branch: the pending up files in the order they would be applied,
/// and its errors, warnings and notices, each in the order the check found them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BranchCheck {
    /// The up files of the branch's new migrations, relative to the tree root, in the order
    /// [`plan`] gives with the base's migrations applied. Empty when an append-only or tree
    /// error stopped the plan.
    pub order: Vec<String>,
    /// The errors, each of which refuses the branch.
    pub errors: Vec<CheckError>,
    /// The warnings, which do not refuse it.
    pub warnings: Vec<CheckWarning>,
    /// The notices, which do not refuse it.
    pub notices: Vec<CheckNotice>,
}

impl BranchCheck {
    /// Whether the branch is accepted: it has no error.
    pub fn is_accepted(&self) -> bool {
        self.errors.is_empty()
    }
}

/// Why the branch is refused. Each error names the file, relative to the tree root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckError {
    /// A file present at the merge base is not on the branch: it was deleted or renamed.
    BaseMissing {
        /// The file at the merge base.
        file: String,
    },
    /// A file present at the merge base has other bytes on the branch.
    BaseChanged {
        /// The file.
        file: String,
    },
    /// The branch's tree is refused by the full validation.
    Tree(TreeError),
    /// The branch's tree does not match the base's migrations as applied.
    Drift(Drift),
    /// The interim narrowing rule refuses a new up file.
    Narrowing(Refusal),
    /// A statement grants or revokes, which no migration may do.
    GrantOrRevoke {
        /// The file.
        file: String,
        /// The statement's first line, counted from 1.
        line: usize,
        /// The statement's text, comments removed and whitespace collapsed.
        statement: String,
    },
    /// A file's text cannot be split safely, so none of it is read.
    Unsplit {
        /// The file.
        file: String,
        /// Why.
        error: LexError,
    },
    /// An up file's irreversible-enum header names a value the file does not add.
    EnumNotAdded {
        /// The up file.
        file: String,
        /// What the header declares.
        declared: IrreversibleEnum,
    },
    /// A new up file holds a code floor narrowing, a narrowing of an object that existed at the
    /// merge base, and has no code-floor header.
    MissingCodeFloor(CodeFloorNarrowing),
    /// A new up file has a code-floor header and holds no code floor narrowing.
    UnneededCodeFloor {
        /// The up file.
        file: String,
        /// The change number the header names.
        change: i64,
    },
}

impl fmt::Display for CheckError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BaseMissing { file } => write!(
                f,
                "{file}: the file is present at the merge base and was deleted or renamed; shipped migration files are append-only"
            ),
            Self::BaseChanged { file } => write!(
                f,
                "{file}: the file is present at the merge base and was edited; shipped migration files are append-only"
            ),
            Self::Tree(error) => error.fmt(f),
            Self::Drift(drift) => drift.fmt(f),
            Self::Narrowing(refusal) => refusal.fmt(f),
            Self::GrantOrRevoke {
                file,
                line,
                statement,
            } => write!(
                f,
                "{file}:{line}: {statement}: a migration may not grant or revoke"
            ),
            Self::Unsplit { file, error } => write!(f, "{file}: {error}"),
            Self::EnumNotAdded { file, declared } => {
                let IrreversibleEnum {
                    schema,
                    type_name,
                    value,
                } = declared;
                write!(
                    f,
                    "{file}: the irreversible-enum header declares {schema}.{type_name}.{value}, but the file adds no such value with a plain literal"
                )
            }
            Self::MissingCodeFloor(CodeFloorNarrowing {
                file,
                line,
                statement,
                narrowing,
                object,
            }) => write!(
                f,
                "{file}:{line}: {statement}: narrows {object} ({narrowing}), a code floor narrowing of an object that existed at the merge base; the file needs the header '-- migrate: code-floor #N', N the merged change that stopped using it"
            ),
            Self::UnneededCodeFloor { file, change } => write!(
                f,
                "{file}: the code-floor header names #{change}, but the file holds no code floor narrowing"
            ),
        }
    }
}

impl Error for CheckError {}

/// Something a branch may hold but should not.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckWarning {
    /// A new migration has no down file.
    MissingDown {
        /// The up file.
        file: String,
    },
    /// A new down file of an up file with the irreversible-enum header deletes or truncates rows.
    DownDeletesRows {
        /// The down file.
        file: String,
        /// The statement's first line, counted from 1.
        line: usize,
        /// The statement's text, comments removed and whitespace collapsed.
        statement: String,
    },
}

impl fmt::Display for CheckWarning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingDown { file } => write!(f, "{file}: the new migration has no down file"),
            Self::DownDeletesRows {
                file,
                line,
                statement,
            } => write!(
                f,
                "{file}:{line}: {statement}: the down of an irreversible enum value deletes or truncates rows"
            ),
        }
    }
}

/// Something the branch does that a reviewer should see.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckNotice {
    /// The interim narrowing rule's advisory on a new up file.
    Advisory(Notice),
    /// A new up file adds an enum value its irreversible-enum header does not declare, or whose
    /// value is not a lone plain literal.
    UndeclaredEnumValue {
        /// The up file.
        file: String,
        /// The statement's first line, counted from 1.
        line: usize,
        /// The statement's text, comments removed and whitespace collapsed.
        statement: String,
    },
}

impl fmt::Display for CheckNotice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Advisory(notice) => notice.fmt(f),
            Self::UndeclaredEnumValue {
                file,
                line,
                statement,
            } => write!(
                f,
                "{file}:{line}: {statement}: adds an enum value no irreversible-enum header declares; a down cannot drop it"
            ),
        }
    }
}

/// Why the check cannot run: the tree at the merge base is refused by the validation, so it is
/// the run that is broken, not the branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BaseRefused {
    /// The base tree's errors, in path order.
    pub errors: Vec<TreeError>,
}

impl fmt::Display for BaseRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the migration tree at the merge base is refused:{}",
            lines(&self.errors)
        )
    }
}

impl Error for BaseRefused {}

/// Checks a branch's tree against the tree at its merge base, both as `(path relative to the
/// tree root, bytes)` pairs.
///
/// It refuses a base file missing or changed on the branch, anything [`validate`] refuses on the
/// branch, a drift from the base's migrations as applied, a narrowing the interim rule refuses
/// over the pending up files in [`plan`] order, a grant or revoke in any up or down file, a file
/// that cannot be split, an irreversible-enum header naming a value its file does not add, a code
/// floor narrowing in a pending up file without a code-floor header, and a code-floor header on a
/// pending up file that holds no code floor narrowing. It warns on a new migration without a down, and on a new down of a header's up file that
/// deletes or truncates rows. Its notices are the rule's advisories and each enum value a new up
/// file adds that no header declares. The order, the narrowing rule, the code floor rules and the
/// enum rules need the plan, so they run only when the append-only rule and the validation find
/// nothing.
pub fn check_against_base(
    base: &[(&str, &[u8])],
    branch: &[(&str, &[u8])],
) -> Result<BranchCheck, BaseRefused> {
    let base_report = validate(base).map_err(|errors| BaseRefused { errors })?;
    let mut check = BranchCheck::default();

    let on_branch: BTreeMap<&str, &[u8]> = branch.iter().copied().collect();
    let mut at_base: Vec<(&str, &[u8])> = base.to_vec();
    at_base.sort_by(|left, right| left.0.cmp(right.0));
    for (file, bytes) in &at_base {
        match on_branch.get(file) {
            None => check.errors.push(CheckError::BaseMissing {
                file: (*file).to_owned(),
            }),
            Some(branch_bytes) if branch_bytes != bytes => {
                check.errors.push(CheckError::BaseChanged {
                    file: (*file).to_owned(),
                });
            }
            Some(_) => {}
        }
    }

    let branch_report = match validate(branch) {
        Ok(report) => Some(report),
        Err(errors) => {
            check
                .errors
                .extend(errors.into_iter().map(CheckError::Tree));
            None
        }
    };

    let base_files: BTreeSet<&str> = base.iter().map(|(file, _)| *file).collect();
    let mut branch_files: Vec<(&str, &str)> = branch
        .iter()
        .filter(|(file, _)| file.ends_with(".up.sql") || file.ends_with(".down.sql"))
        .filter_map(|(file, bytes)| Some((*file, std::str::from_utf8(bytes).ok()?)))
        .collect();
    branch_files.sort_by(|left, right| left.0.cmp(right.0));
    let mut statements: BTreeMap<&str, Vec<Statement>> = BTreeMap::new();

    if let Some(report) = branch_report.as_ref().filter(|_| check.errors.is_empty()) {
        match plan(report, branch, &recorded(&base_report, base)) {
            Err(drifts) => check
                .errors
                .extend(drifts.into_iter().map(CheckError::Drift)),
            Ok(planned) => {
                let pending = planned.pending;
                check.order = pending
                    .iter()
                    .map(|migration| migration.up.clone())
                    .collect();
                let texts: Vec<(&str, &str)> = pending
                    .iter()
                    .map(|migration| (migration.up.as_str(), text_of(branch, &migration.up)))
                    .collect();
                let verdict = narrowing::check(&texts);
                check.errors.extend(
                    verdict
                        .refusals
                        .into_iter()
                        .filter(|refusal| matches!(refusal, Refusal::Narrowing { .. }))
                        .map(CheckError::Narrowing),
                );
                check
                    .notices
                    .extend(verdict.advisories.into_iter().map(CheckNotice::Advisory));
                grant_scan(&branch_files, &mut statements, &mut check);
                let base_ups: Vec<(&str, &str)> = base
                    .iter()
                    .filter(|(file, _)| file.ends_with(".up.sql"))
                    .filter_map(|(file, bytes)| Some((*file, std::str::from_utf8(bytes).ok()?)))
                    .collect();
                let floors = narrowing::code_floor_narrowings(&base_ups, &texts);
                for migration in &pending {
                    code_floor_rules(migration, &floors, &statements, &mut check);
                }
                for migration in &pending {
                    enum_rules(migration, &statements, &mut check);
                }
                warnings(
                    &pending,
                    &report.migrations,
                    &base_files,
                    &statements,
                    &mut check,
                );
                return Ok(check);
            }
        }
    }
    grant_scan(&branch_files, &mut statements, &mut check);
    Ok(check)
}

/// The text of a branch file, empty when it is missing or not UTF-8, which the validation
/// refuses.
fn text_of<'a>(branch: &[(&str, &'a [u8])], file: &str) -> &'a str {
    branch
        .iter()
        .find(|(path, _)| *path == file)
        .and_then(|(_, bytes)| std::str::from_utf8(bytes).ok())
        .unwrap_or_default()
}

/// Splits every up and down file of the branch, keeping its statements in `statements`, and
/// refuses each grant or revoke, and each file that cannot be split.
fn grant_scan<'a>(
    files: &[(&'a str, &str)],
    statements: &mut BTreeMap<&'a str, Vec<Statement>>,
    check: &mut BranchCheck,
) {
    for (file, text) in files {
        match split(text) {
            Err(error) => check.errors.push(CheckError::Unsplit {
                file: (*file).to_owned(),
                error,
            }),
            Ok(split) => {
                for statement in split
                    .iter()
                    .filter(|statement| classify(statement) == Kind::GrantOrRevoke)
                {
                    check.errors.push(CheckError::GrantOrRevoke {
                        file: (*file).to_owned(),
                        line: statement.line,
                        statement: statement.text.clone(),
                    });
                }
                statements.insert(file, split);
            }
        }
    }
}

/// The code floor rules on a pending up file: each of its code floor narrowings needs a
/// code-floor header, and a header needs a code floor narrowing. A file that cannot be split is
/// refused by the grant scan already, so its header is not judged.
fn code_floor_rules(
    migration: &Migration,
    floors: &[CodeFloorNarrowing],
    statements: &BTreeMap<&str, Vec<Statement>>,
    check: &mut BranchCheck,
) {
    let mut in_file = floors
        .iter()
        .filter(|floor| floor.file == migration.up)
        .peekable();
    match migration.code_floor {
        None => check
            .errors
            .extend(in_file.cloned().map(CheckError::MissingCodeFloor)),
        Some(change)
            if in_file.peek().is_none() && statements.contains_key(migration.up.as_str()) =>
        {
            check.errors.push(CheckError::UnneededCodeFloor {
                file: migration.up.clone(),
                change,
            });
        }
        Some(_) => {}
    }
}

/// The enum rules on a pending up file: its header must name a value it adds, and each value it
/// adds that the header does not declare is a notice. A file that cannot be split is refused by
/// the grant scan already.
fn enum_rules(
    migration: &Migration,
    statements: &BTreeMap<&str, Vec<Statement>>,
    check: &mut BranchCheck,
) {
    let Some(statements) = statements.get(migration.up.as_str()) else {
        return;
    };
    let declared = migration.irreversible_enum.as_ref();
    let is_declared = |name: &narrowing::Name, value: &Option<String>| {
        declared.is_some_and(|declared| {
            declared.schema == name.schema
                && declared.type_name == name.name
                && value.as_deref() == Some(declared.value.as_str())
        })
    };
    let mut added = false;
    for statement in statements {
        for (name, value) in read(statement).enum_values {
            if is_declared(&name, &value) {
                added = true;
            } else {
                check.notices.push(CheckNotice::UndeclaredEnumValue {
                    file: migration.up.clone(),
                    line: statement.line,
                    statement: statement.text.clone(),
                });
            }
        }
    }
    if let Some(declared) = declared.filter(|_| !added) {
        check.errors.push(CheckError::EnumNotAdded {
            file: migration.up.clone(),
            declared: declared.clone(),
        });
    }
}

/// The warnings: each pending migration without a down, and each statement that deletes or
/// truncates rows in a down new on the branch whose up has the irreversible-enum header, the
/// down of a base migration included.
fn warnings(
    pending: &[&Migration],
    migrations: &[Migration],
    base_files: &BTreeSet<&str>,
    statements: &BTreeMap<&str, Vec<Statement>>,
    check: &mut BranchCheck,
) {
    for migration in pending.iter().filter(|migration| migration.down.is_none()) {
        check.warnings.push(CheckWarning::MissingDown {
            file: migration.up.clone(),
        });
    }
    for migration in migrations
        .iter()
        .filter(|migration| migration.irreversible_enum.is_some())
    {
        let Some(down) = migration
            .down
            .as_ref()
            .filter(|down| !base_files.contains(down.file.as_str()))
        else {
            continue;
        };
        let Some(statements) = statements.get(down.file.as_str()) else {
            continue;
        };
        for statement in statements
            .iter()
            .filter(|statement| deletes_rows(statement))
        {
            check.warnings.push(CheckWarning::DownDeletesRows {
                file: down.file.clone(),
                line: statement.line,
                statement: statement.text.clone(),
            });
        }
    }
}

/// Whether a statement deletes or truncates rows: it starts with `delete` or `truncate`, or is a
/// `with` or a `merge` holding a `delete` word, such as `MERGE … WHEN MATCHED THEN DELETE`.
fn deletes_rows(statement: &Statement) -> bool {
    let tokens = &statement.tokens;
    match word_at(tokens, 0) {
        Some("delete" | "truncate") => true,
        Some("with" | "merge") => tokens
            .iter()
            .any(|token| matches!(token, Token::Word(word) if word == "delete")),
        _ => false,
    }
}
