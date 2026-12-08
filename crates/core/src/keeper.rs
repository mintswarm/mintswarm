//! The keeper, design §8. [`checks`] decides whether a factory pull request may be merged, from
//! the facts the caller has read. [`pr`] holds the keeper's pull request operations, a PR
//! snapshot, labels with the re-add rule, a check run and keyed or external comments, and the
//! marker guard that refuses a foreign `<!-- mintswarm:` line in external text.

pub mod checks;
pub mod pr;
