//! The dependency tools, the ports of the scripts under `.mintswarm/dogfood/dependencies/`.
//!
//! [`new_packages`] is the port of `dependencies/new-packages.py`: it lists the packages a change
//! adds or upgrades, from the lockfiles at the base and the head, for the review stage's
//! dependency verdict.
//!
//! [`archive`] is the bounded in-memory reader for crate and npm tarballs that prefetch reads
//! packages through.
//!
//! [`transport`] is the dependency transport, the only HTTP client of every module in this tree:
//! HTTPS to the package registries and `api.osv.dev`, with no proxy, redirect, cookie or
//! credential. [`advisories`] is the advisory source the dependency screen reads advisories
//! through, with OSV as its first implementation, over that transport.
//!
//! [`typosquat`] is the typosquat rule both dependency screen modes apply, over the reference
//! list `defaults/dependencies/popular-names.json` embedded at build time.

pub mod advisories;
pub mod archive;
pub mod new_packages;
pub mod transport;
pub mod typosquat;
