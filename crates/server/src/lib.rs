//! The mintswarm control-plane server. [`serve`] runs the control plane under its leader lock
//! with its health routes, the webhook receiver and the watch listener, and [`webhooks`] is the
//! receiver for the GitHub Apps' webhooks, which the `webhooks` subcommand drains to a log
//! file, one JSON line per delivery.

pub mod serve;
pub mod webhooks;
