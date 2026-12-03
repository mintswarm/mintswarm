//! Registered runners for tests: [`register_runner`] stores a registration token for a project
//! and registers a runner with it, as the presence fixtures need before a `Hello`.

use std::time::Duration;

use deadpool_postgres::Pool;
use mintswarm_domain::ids::{ProjectId, RunnerId};

use crate::registry::{PgRegistry, Registered, Registration, RegistryError};

/// The public key every fixture runner registers with.
pub const FIXTURE_KEY: [u8; 32] = [7; 32];

/// Registers `runner` to `project` on `pool`'s database, with a one-use token of its own, the
/// [`FIXTURE_KEY`] and no remotes. The project must be stored.
pub async fn register_runner(
    pool: &Pool,
    project: &ProjectId,
    runner: &RunnerId,
) -> Result<Registered, RegistryError> {
    let registry = PgRegistry::new(pool.clone());
    let token = format!("fixture-token-{}-{}", project.0, runner.0);
    registry
        .create_token(project, &token, Duration::from_secs(3600), 1, &[])
        .await?;
    registry
        .register(Registration {
            runner: runner.clone(),
            token,
            public_key: FIXTURE_KEY.to_vec(),
            host: "fixture-host".to_owned(),
            protocol_minor: 0,
            remotes: Vec::new(),
        })
        .await
}
