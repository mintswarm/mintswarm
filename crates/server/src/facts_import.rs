//! `mintswarm-server facts import`: loads the fact journal's day files into the plane's facts
//! table. Every day file is read through [`journal::read`] before the database is reached, so a
//! journal that cannot be read stores nothing. One connection is then taken, so a database that
//! cannot be reached fails the import whatever the journal holds. The days are then appended oldest first, one
//! [`PgFacts::append`] per day file with its lines in file order, so feed order is journal write
//! order while nothing else appends meanwhile. The store drops exact copies, so a second import
//! stores nothing and reports every record as already there.
//!
//! The journal is `--journal` when given, else [`journal_dir`] resolves it from the environment
//! by the runner's rule, [`journal::directory`]; neither naming one is a refusal.
//!
//! The import decodes nothing itself: the reader decodes each line, and the store splits and
//! encodes each record.

use std::ffi::OsStr;
use std::io::Write;
use std::path::{Path, PathBuf};

use mintswarm_core::facts::{FactsAppended, PgFacts, PgFactsError};
use mintswarm_core::plane::{self, Config};
use mintswarm_proto::otlp::journal::{self, Day, NoDirectory, ReadError};

use crate::token::error_line;

/// The exit code of a refusal before the journal or the database is reached.
pub const REFUSED: u8 = 2;
/// The exit code of a failure reading the journal or in the database.
pub const FAILED: u8 = 1;

/// The journal to import: `flag`, `--journal`, when given, else [`journal::directory`] of
/// `journal_env`, the value of `MINTSWARM_JOURNAL`, and `home`, the value of `HOME`, the
/// directory the runner writes.
pub fn journal_dir(
    flag: Option<&Path>,
    journal_env: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Result<PathBuf, NoDirectory> {
    match flag {
        Some(dir) => Ok(dir.to_path_buf()),
        None => journal::directory(journal_env, home),
    }
}

/// The command's name, as the error line spells it.
const NAME: &str = "facts import";

/// Why the import did not finish.
#[derive(Debug, thiserror::Error)]
enum ImportError {
    #[error("{} is not a journal directory", path.display())]
    NotADirectory { path: PathBuf },
    #[error("cannot read {}", path.display())]
    Missing {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error(transparent)]
    Read(#[from] ReadError),
    #[error("cannot open a connection pool")]
    Pool,
    #[error("cannot connect to the database")]
    Connect,
    #[error("cannot append {}", path.display())]
    Append {
        path: PathBuf,
        #[source]
        source: PgFactsError,
    },
}

/// What the import did, summed over its day files.
#[derive(Debug, Default)]
struct Report {
    /// The skip lines, in write order.
    lines: Vec<String>,
    stored: u64,
    already: u64,
    skipped: usize,
}

/// Imports the day files in `journal` into the facts table of the database `config` names.
/// Gives 0 when done, skipped lines included, with one line per skipped line on `stdout` in
/// write order and then `stored S, already there A, skipped K`. Otherwise writes nothing to
/// `stdout` and one `mintswarm-server facts import: ` line to `stderr`, and gives [`FAILED`].
pub async fn run(
    journal: &Path,
    config: &Config,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> u8 {
    match import(journal, config).await {
        Ok(report) => {
            let mut text = String::new();
            for line in &report.lines {
                text.push_str(line);
                text.push('\n');
            }
            text.push_str(&format!(
                "stored {}, already there {}, skipped {}\n",
                report.stored, report.already, report.skipped
            ));
            // The rows are stored; a stdout that fails leaves only the report unwritten.
            let _ = stdout
                .write_all(text.as_bytes())
                .and_then(|()| stdout.flush());
            0
        }
        Err(error) => {
            // Nothing more can be done when stderr fails too; the exit code still says it.
            let _ = writeln!(stderr, "{}", error_line(NAME, &error));
            FAILED
        }
    }
}

async fn import(dir: &Path, config: &Config) -> Result<Report, ImportError> {
    let days = read_all(dir)?;
    let pool = plane::open_pool(config).map_err(|_| ImportError::Pool)?;
    // The pool connects lazily, and a journal without decodable lines appends nothing, so one
    // connection is taken here for an unreachable database to fail whatever the journal holds.
    // It goes back to the pool at once, for the appends to take.
    drop(pool.get().await.map_err(|_| ImportError::Connect)?);
    let store = PgFacts::new(pool);
    let mut report = Report::default();
    for day in days {
        for skipped in &day.skipped {
            report
                .lines
                .push(format!("{}: {}", skipped.path.display(), skipped.reason));
        }
        report.skipped += day.skipped.len();
        if day.lines.is_empty() {
            continue;
        }
        let exports: Vec<_> = day.lines.into_iter().map(|line| line.export).collect();
        let appended = store
            .append(&exports)
            .await
            .map_err(|source| ImportError::Append {
                path: day.path.clone(),
                source,
            })?;
        add(&mut report, &day.path, appended);
    }
    Ok(report)
}

/// Every day file of `dir`, oldest first, read whole before anything is stored.
fn read_all(dir: &Path) -> Result<Vec<Day>, ImportError> {
    let metadata = std::fs::metadata(dir).map_err(|source| ImportError::Missing {
        path: dir.to_owned(),
        source,
    })?;
    if !metadata.is_dir() {
        return Err(ImportError::NotADirectory {
            path: dir.to_owned(),
        });
    }
    let mut days = journal::read(dir)?.collect::<Result<Vec<_>, _>>()?;
    // The reader gives the newest day first.
    days.reverse();
    Ok(days)
}

/// Adds what one day's append did to `report`.
fn add(report: &mut Report, path: &Path, appended: FactsAppended) {
    report.stored += appended.stored;
    report.already += appended.already;
    report.skipped += appended.refused.len();
    for _ in &appended.refused {
        report
            .lines
            .push(format!("{}: a record the store refused", path.display()));
    }
}
