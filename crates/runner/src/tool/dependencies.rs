//! The dependency tools, the ports of the scripts under `.mintswarm/dogfood/dependencies/`.
//!
//! [`new_packages`] is the port of `dependencies/new-packages.py`: it lists the packages a change
//! adds or upgrades, from the lockfiles at the base and the head, for the review stage's
//! dependency verdict.
//!
//! [`prefetch`] is the port of `dependencies/prefetch.py`: it fetches the registry metadata and
//! the build or install code of those packages over the transport, narrowed to the registry
//! hosts, for the same verdict.
//!
//! [`screen`] is the port of `dependencies/screen.py`. Its review mode screens those packages from
//! the metadata [`prefetch`] left, the advisory source and the typosquat rule, and records each
//! screened or unscreened with its flags, for the same verdict. Its plan mode screens the packages
//! a plan's footprint declares, from the registries over the transport, with a bounded walk of
//! their dependency data, the same advisory source and rule, for the plan approval.
//!
//! [`archive`] is the bounded in-memory reader for crate and npm tarballs that [`prefetch`] reads
//! packages through.
//!
//! [`transport`] is the dependency transport, the only HTTP client of every module in this tree:
//! HTTPS to the package registries and `api.osv.dev`, with no proxy, redirect, cookie or
//! credential. [`advisories`] is the advisory source the dependency screen reads advisories
//! through, with OSV as its first implementation, over that transport.
//!
//! [`typosquat`] is the typosquat rule both dependency screen modes apply, over a reference list
//! given as text; `crate::popular_names` embeds the runner's copy.

pub mod advisories;
pub mod archive;
pub mod new_packages;
pub mod prefetch;
pub mod screen;
pub mod transport;
pub mod typosquat;
