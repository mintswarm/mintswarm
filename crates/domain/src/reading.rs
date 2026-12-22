//! Helpers the frontmatter data types and the frontmatter reader share when they read a document.

use serde::{Deserialize, Deserializer};

/// Reads `null` as the type's default, so that `null` and an absent key mean the same.
///
/// # Errors
///
/// What the type's own deserialiser refuses.
pub fn null_as_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

/// The ids that occur more than once, each once, in order of first use.
pub fn repeated<'a>(ids: impl IntoIterator<Item = &'a str>) -> Vec<&'a str> {
    let mut seen: Vec<&str> = Vec::new();
    let mut repeated: Vec<&str> = Vec::new();
    for id in ids {
        if !seen.contains(&id) {
            seen.push(id);
        } else if !repeated.contains(&id) {
            repeated.push(id);
        }
    }
    repeated
}
