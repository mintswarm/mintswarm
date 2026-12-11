//! The keeper, design §8. [`checks`] decides whether a factory pull request may be merged, from
//! the facts the caller has read. [`pr`] holds the keeper's pull request operations, a PR
//! snapshot, labels with the re-add rule, a check run, keyed or external comments, closing and
//! reopening, and approving waiting workflow runs, and the marker guard that refuses a foreign
//! `<!-- mintswarm:` line in external text. [`review`] holds the review posting rule: one review
//! that comments or asks for changes, never approves, with line comments where the diff holds
//! the finding's position. [`land`] is the keeper's land operation: it reads a pull request's
//! facts, resolves the bot review threads [`threads`] finds answered, and squash-merges the pull
//! request at its approved head once every guard holds.

pub mod checks;
pub mod land;
pub mod pr;
pub mod review;
pub mod threads;
