//! `mintswarm-server tool`: the plane's jobs and built-ins, each run for one subject from the
//! command line, as `mintswarm-runner tool` runs the runner's tools. Each entry is named after the
//! job or built-in it runs and calls the same code the plane runs, so the dogfood session reaches
//! a plane job through the plane app rather than a code path of its own.
//!
//! - [`file_tickets`]: `tool file-tickets`, the `file_tickets` built-in for one parent: an
//!   approved decomposition's children filed as the keeper.

pub mod file_tickets;
