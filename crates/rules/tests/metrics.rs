//! `mintswarm_rules::metrics`: the fold, the per-item view, figures, window attribution, the
//! token, round and tool-call figures, the renderers, and the figures' rustdoc.

#![cfg(test)]

// The test crate's root is this file, so its modules under `metrics/` are named by path.

#[path = "metrics/support.rs"]
mod support;

#[path = "metrics/figure.rs"]
mod figure;
#[path = "metrics/fold.rs"]
mod fold;
#[path = "metrics/items.rs"]
mod items;
#[path = "metrics/render.rs"]
mod render;
#[path = "metrics/rounds.rs"]
mod rounds;
#[path = "metrics/rustdoc.rs"]
mod rustdoc;
#[path = "metrics/tokens.rs"]
mod tokens;
#[path = "metrics/tool_calls.rs"]
mod tool_calls;
#[path = "metrics/window.rs"]
mod window;
