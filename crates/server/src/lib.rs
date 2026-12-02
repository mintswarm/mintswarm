//! The mintswarm control-plane server. [`serve`] runs the control plane under its leader lock
//! with its health routes, the webhook receiver and the watch listener, and [`webhooks`] is the
//! receiver for the GitHub Apps' webhooks, which the `webhooks` subcommand drains to a log
//! file, one JSON line per delivery. [`check`] holds the live checks of the plane's own files,
//! which the `check` subcommand runs on the files given as arguments. [`token`] mints an
//! installation token for one repository as the bee or the keeper, which the `token` subcommand
//! prints alone on stdout.

pub mod check;
pub mod serve;
pub mod token;
pub mod webhooks;
