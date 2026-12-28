//! What the runner hands a coding-agent harness and asks of it: the stage definitions rendered
//! from the trusted store at a job's base commit, the harness-neutral [`adapter`] trait with the
//! launches, transcripts and availability it gives, the Claude agent format and the Claude Code
//! adapter of [`claude`], what the harness experiments [`recorded`] of each harness version, and
//! the usage limits of the harness accounts, which [`usage`] polls.

pub mod adapter;
pub mod claude;
pub mod recorded;
pub mod render;
#[cfg(test)]
mod tests;
pub mod usage;
