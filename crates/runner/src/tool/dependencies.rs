//! The dependency tools, the ports of the scripts under `.mintswarm/dogfood/dependencies/`.
//!
//! [`new_packages`] is the port of `dependencies/new-packages.py`: it lists the packages a change
//! adds or upgrades, from the lockfiles at the base and the head, for the review stage's
//! dependency verdict.

pub mod new_packages;
