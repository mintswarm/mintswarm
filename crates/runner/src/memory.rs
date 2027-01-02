//! The runner's memory work over the layout and output check of `mintswarm_rules::memory`: the
//! runner's clone of the memory store, which fetches it and reads the memories at a revision, is
//! [`store`], recall's ranking of them is [`recall`], and the save path, which writes one memory
//! on its own branch, pushes it and opens its pull request, is [`save`].

pub mod recall;
pub mod save;
pub mod store;
#[cfg(test)]
pub(crate) mod tests;
