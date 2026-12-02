//! What the runner hands a coding-agent harness: for now, the stage definitions rendered from
//! the trusted store at a job's base commit, and the Claude agent format of [`claude`].

pub mod claude;
pub mod render;
#[cfg(test)]
mod tests;
