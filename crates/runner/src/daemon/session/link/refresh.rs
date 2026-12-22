//! The refresher of one open stream generation: it presents a refreshed access token on the
//! generation's stream with `Reauthenticate`, without reconnecting.
//!
//! It starts when the generation's `HelloAccepted` is read, on a link with a token source. Every
//! period it first checks that its generation's stream is still the current one and open, and
//! stops when it is not: a newer generation, an end or the link's close. It then asks for the
//! current token, with no lock held, and sends it in a `Reauthenticate` on that stream, looked up
//! again under the state lock, only when it differs from the token the stream last presented.
//! It keeps no handle on the stream, so it never holds a replaced stream open.
//!
//! A token that cannot be had is logged by its error class, which names no token, and the
//! refresher tries again at the next period; the token source decides when a token is due.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use mintswarm_proto::common::v1::Secret;
use mintswarm_proto::runner::v1 as wire;
use tokio::time::{Instant, MissedTickBehavior};
use wire::connect_request;

use super::Shared;
use crate::plane_auth::AuthError;

/// Runs generation `number`'s refresher every `period`, starting from the token `presented` on
/// its `Connect`, until its stream is gone or not open. `fetch` gives the current token.
pub(super) async fn run<F, T>(
    shared: Arc<Shared>,
    number: u64,
    mut presented: Option<Secret>,
    period: Duration,
    mut fetch: F,
) where
    F: FnMut() -> T + Send,
    T: Future<Output = Result<Secret, AuthError>> + Send,
{
    let mut ticks = tokio::time::interval_at(Instant::now() + period, period);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        if !is_open(&shared, number) {
            return;
        }
        let token = match fetch().await {
            Ok(token) => token,
            Err(error) => {
                shared.log(format_args!(
                    "generation {number}: cannot refresh the access token: {error}"
                ));
                continue;
            }
        };
        if presented.as_ref() == Some(&token) {
            continue;
        }
        let sent = shared
            .lock()
            .stream_of(number)
            .filter(|stream| stream.open)
            .is_some_and(|stream| {
                stream
                    .outbound
                    .send(wire::ConnectRequest {
                        body: Some(connect_request::Body::Reauthenticate(
                            wire::Reauthenticate {
                                access_token: Some(token.clone()),
                            },
                        )),
                    })
                    .is_ok()
            });
        if !sent {
            return;
        }
        shared.log(format_args!(
            "generation {number}: sent Reauthenticate with a refreshed access token"
        ));
        presented = Some(token);
    }
}

/// Whether generation `number`'s stream is the current one and open.
fn is_open(shared: &Shared, number: u64) -> bool {
    shared
        .lock()
        .stream_of(number)
        .is_some_and(|stream| stream.open)
}
