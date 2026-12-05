//! The plan's footprint, read from the `footprint` key of the plan's frontmatter: `plan_footprint`
//! in `.mintswarm/dogfood/plan-approval/floor.py`.
//!
//! The types and the footprint's rules are the domain's ([`mintswarm_domain::plan`]): a plan
//! whose frontmatter [`crate::frontmatter::read`] accepts holds a checked footprint, or none when
//! it is `failed`. Prose is never read.

use std::fmt;

pub use mintswarm_domain::plan::{Assumption, Dependency, Footprint};

use crate::frontmatter;

/// The reason when the plan's frontmatter does not read, or is not a plan's.
pub const NOT_USABLE: &str = "the plan's frontmatter is not usable";

/// The reason when the plan's frontmatter reads but holds no footprint, as a `failed` plan may.
pub const NO_FOOTPRINT: &str = "the plan's frontmatter holds no footprint";

/// Why the plan has no usable footprint: the `footprint` rule's reason, [`NOT_USABLE`] or
/// [`NO_FOOTPRINT`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FootprintError {
    message: &'static str,
}

impl FootprintError {
    /// The `footprint` rule's reason.
    pub fn message(&self) -> &str {
        self.message
    }
}

impl fmt::Display for FootprintError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message)
    }
}

impl std::error::Error for FootprintError {}

/// The footprint of the plan `text`, from its frontmatter; a `failed` plan's too, when it has
/// one.
///
/// # Errors
///
/// [`NOT_USABLE`] when the frontmatter does not read or is not a plan's, and [`NO_FOOTPRINT`]
/// when it holds no footprint.
pub fn read(text: &str) -> Result<Footprint, FootprintError> {
    let document = frontmatter::read(text).map_err(|_| FootprintError {
        message: NOT_USABLE,
    })?;
    let data = document.frontmatter.plan().ok_or(FootprintError {
        message: NOT_USABLE,
    })?;
    data.footprint.clone().ok_or(FootprintError {
        message: NO_FOOTPRINT,
    })
}
