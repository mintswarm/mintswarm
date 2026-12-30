//! `mintswarm-server confirm <code>`: the host command that confirms an administration action
//! with a one-time code `BeginHostConfirm` issued, opening the code's session's admin window for
//! the code's purpose alone.
//!
//! It works in three phases:
//!
//! 1. **Lookup.** In a transaction that only reads and is then rolled back, it reads the code's
//!    host confirmation without locking it, its session and the session's identity. An unknown,
//!    used or expired code is refused with a message that says which, and so are a stored
//!    purpose that is not a plane administration action and a session or identity that is gone;
//!    nothing is asked.
//! 2. **Prompt.** It prints the session's identity, provider, client kind, host, creation time
//!    and the purpose, one line each, the client kind and the purpose as their value names in
//!    lower case without their prefix, then asks for `yes` and reads one line. No transaction or
//!    lock is held while it waits. Only `yes`, trimmed and in any ASCII case, goes on; anything
//!    else, or the end of input, declines with nothing written.
//! 3. **Confirm.** In a new transaction it uses the code and opens the window through
//!    [`admin_window::open_by_host_confirmation`], which locks the code and checks it again, so
//!    a code used or expired while the prompt waited is refused. It commits only when the
//!    window opened, and rolls back otherwise.
//!
//! It gives 0 when the window opened and [`FAILED`] for every refusal, a declined prompt or a
//! database failure, with one `mintswarm-server confirm: ` line on stderr. [`REFUSED`] is the
//! binary's code for a refusal before the database is reached.

use std::io::{BufRead, Write};
use std::time::SystemTime;

use mintswarm_core::admin_window::{self, HostConfirmed};
use mintswarm_core::auth_service::host_pool;
use mintswarm_core::auth_store::{AuthStoreError, host_confirmations, identities, sessions};
use mintswarm_core::ext::{PgTx, PgTxError};
use mintswarm_core::plane::Config;
use mintswarm_domain::auth::{AdminPurpose, Identity, OneTimeRefusal, Session, TokenHash};
use mintswarm_domain::time::format_rfc3339_utc;

use crate::token::error_line;

/// The exit code of a refusal before the database is reached.
pub const REFUSED: u8 = 2;
/// The exit code of a refused code, a declined prompt or a failure in or after reaching the
/// database.
pub const FAILED: u8 = 1;

/// The command's name in its error lines.
const NAME: &str = "confirm";

/// Why `confirm` did not open the window. No case shows the code.
#[derive(Debug, thiserror::Error)]
enum ConfirmError {
    #[error("the code is not known")]
    Unknown,
    #[error("the code is already used")]
    Used,
    #[error("the code has expired")]
    Expired,
    #[error("the code's purpose is not a plane administration action")]
    NotPlanePurpose,
    #[error("the code's session is gone")]
    SessionGone,
    #[error("the session's identity is gone")]
    IdentityGone,
    #[error("declined; nothing was written")]
    Declined,
    #[error("the database connection pool could not be built")]
    Pool,
    #[error("the plane's database failed")]
    Tx(#[source] PgTxError),
    #[error("the plane's database failed")]
    Store(#[source] AuthStoreError),
    #[error("the output could not be written to stdout")]
    Write,
}

impl From<OneTimeRefusal> for ConfirmError {
    fn from(refusal: OneTimeRefusal) -> Self {
        match refusal {
            OneTimeRefusal::Used => Self::Used,
            OneTimeRefusal::Expired => Self::Expired,
        }
    }
}

/// What the lookup read: the session and its identity, and the code's purpose.
struct Facts {
    session: Session,
    identity: Identity,
    purpose: AdminPurpose,
}

/// Runs `confirm` for `code` on the database `config` names, with the time from `clock`,
/// reading the answer to its prompt from `stdin`. Gives 0 when the window opened; otherwise
/// writes one `mintswarm-server confirm: ` line to `stderr` and gives [`FAILED`], as the module
/// says.
pub async fn run(
    code: &str,
    config: &Config,
    clock: &dyn Fn() -> SystemTime,
    stdin: &mut impl BufRead,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> u8 {
    match execute(code, config, clock, stdin, stdout).await {
        Ok(()) => 0,
        Err(error) => {
            // Nothing more can be done when stderr fails too; the exit code still says it.
            let _ = writeln!(stderr, "{}", error_line(NAME, &error));
            FAILED
        }
    }
}

async fn execute(
    code: &str,
    config: &Config,
    clock: &dyn Fn() -> SystemTime,
    stdin: &mut impl BufRead,
    stdout: &mut impl Write,
) -> Result<(), ConfirmError> {
    let pool = host_pool(config).map_err(|_| ConfirmError::Pool)?;
    let hash = TokenHash::of(code.as_bytes());

    let tx = PgTx::begin(&pool).await.map_err(ConfirmError::Tx)?;
    let read = lookup(&tx, &hash, clock()).await;
    // The lookup wrote nothing; a failed rollback closes the connection.
    let _ = tx.rollback().await;
    let facts = read?;

    prompt(&facts, stdout).map_err(|_| ConfirmError::Write)?;
    let mut answer = String::new();
    if stdin.read_line(&mut answer).is_err() || !answer.trim().eq_ignore_ascii_case("yes") {
        return Err(ConfirmError::Declined);
    }

    let tx = PgTx::begin(&pool).await.map_err(ConfirmError::Tx)?;
    let confirmed = match admin_window::open_by_host_confirmation(&tx, &hash, clock()).await {
        Ok(confirmed) => confirmed,
        Err(error) => {
            let _ = tx.rollback().await;
            return Err(ConfirmError::Store(error));
        }
    };
    let refusal = match confirmed {
        HostConfirmed::Opened(confirmation) => {
            tx.commit().await.map_err(ConfirmError::Tx)?;
            return writeln!(
                stdout,
                "the admin window is open for {}",
                purpose_label(&confirmation.purpose)
            )
            .and_then(|()| stdout.flush())
            .map_err(|_| ConfirmError::Write);
        }
        HostConfirmed::Missing => ConfirmError::Unknown,
        HostConfirmed::Refused(refusal) => refusal.into(),
        HostConfirmed::NotPlanePurpose => ConfirmError::NotPlanePurpose,
        HostConfirmed::SessionGone => ConfirmError::SessionGone,
    };
    // The rollback undoes the code's use; a failed rollback closes the connection.
    let _ = tx.rollback().await;
    Err(refusal)
}

/// The facts of the code of `hash` at `now`, read without a lock, or the refusal that applies.
async fn lookup(tx: &PgTx, hash: &TokenHash, now: SystemTime) -> Result<Facts, ConfirmError> {
    let confirmation = host_confirmations::find(tx, hash)
        .await
        .map_err(ConfirmError::Store)?
        .ok_or(ConfirmError::Unknown)?;
    confirmation.check(now)?;
    if !admin_window::is_plane_purpose(&confirmation.purpose) {
        return Err(ConfirmError::NotPlanePurpose);
    }
    let session = sessions::find(tx, &confirmation.session)
        .await
        .map_err(ConfirmError::Store)?
        .ok_or(ConfirmError::SessionGone)?;
    let identity = identities::find(tx, &session.identity)
        .await
        .map_err(ConfirmError::Store)?
        .ok_or(ConfirmError::IdentityGone)?;
    Ok(Facts {
        session,
        identity,
        purpose: confirmation.purpose,
    })
}

/// Prints the facts, one line each, and the prompt.
fn prompt(facts: &Facts, stdout: &mut impl Write) -> std::io::Result<()> {
    let session = &facts.session;
    writeln!(
        stdout,
        "identity: {} ({})",
        facts.identity.display_name, facts.identity.id.0
    )?;
    writeln!(stdout, "provider: {}", session.provider.0)?;
    writeln!(
        stdout,
        "client kind: {}",
        value_label(&session.client_kind.0, "CLIENT_KIND_")
    )?;
    writeln!(
        stdout,
        "host: {}",
        session.host.as_deref().unwrap_or("none")
    )?;
    writeln!(
        stdout,
        "created: {}",
        format_rfc3339_utc(session.created_at)
    )?;
    writeln!(stdout, "purpose: {}", purpose_label(&facts.purpose))?;
    write!(
        stdout,
        "Type yes to open this session's admin window for this purpose: "
    )?;
    stdout.flush()
}

/// `purpose` as printed: its value name in lower case, without `ACTION_KIND_`.
fn purpose_label(purpose: &AdminPurpose) -> String {
    value_label(&purpose.0, "ACTION_KIND_")
}

/// An auth.v1 enum value name `name` as printed: in lower case, without its `prefix`.
fn value_label(name: &str, prefix: &str) -> String {
    name.strip_prefix(prefix)
        .unwrap_or(name)
        .to_ascii_lowercase()
}
