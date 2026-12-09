//! The tenet format: the types that define it, from which `mintswarm_tenets::schemas` generates
//! the YAML schemas that `mintswarm-tenets schema` prints and `cargo xtask schemas --api api` commits in
//! `api/schemas/tenets/v1/`.
//!
//! - [`Manifest`] is a repository's export declaration, `.mintswarm/tenets.yaml`.
//! - [`Pack`] is a pack's own description, `pack.yaml`, with its parameters, tools and gates.
//! - [`FrontMatter`] heads each tenet, `tenets/<slug>.md`.
//! - [`Settings`] is the import configuration, the `tenets` section of the factory definitions.
//! - [`Selection`] is what a stage renders its tenets for, and [`Profile`] the target system
//!   and domains a repository declares for a component.
//! - [`names`] holds the name types, each defined once by a grammar that gives both its schema
//!   pattern and its matcher.
//!
//! The rules that span documents (ids match their files, gates use declared tools, a tenet
//! narrows its pack) are checked by `crates/tenets`, not here.

mod manifest;
pub mod names;
mod pack;
mod selection;
mod settings;
mod system;
mod tenet;

pub use manifest::{ExportedPack, Intent, Manifest};
pub use pack::{
    DeriveSource, FileFormat, Gate, Installable, Output, Pack, Package, Parameter, ParameterType,
    RoleTool, Run, Scalar, SingleTool, Tool,
};
pub use selection::{Profile, Selection};
pub use settings::{
    Conventions, HASH_PATTERN, Origin, Override, Pin, Precedence, RuleError, Settings, Source,
    is_hash,
};
pub use system::{LANG, NOT_CANONICAL, System, SystemError};
pub use tenet::{Applies, Bounds, Check, Condition, FrontMatter, Kind, Line, LineError, Strength};
