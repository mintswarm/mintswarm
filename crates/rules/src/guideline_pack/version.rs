//! The version rule: a changed pack whose `pack.yaml` exists at the merge base has the merge
//! base's version plus one, and any other changed pack is new and has version 1.

use mintswarm_domain::records::Json;

use super::{History, typed, yaml};
use crate::exit::Unusable;

/// The `version-bump` violations of the pack whose top-level mapping is `data` and whose history
/// is `history`. A changed pack's merge-base version that cannot be read is [`Unusable`].
pub(super) fn violations(
    data: &Json,
    history: &History,
) -> Result<Vec<(&'static str, String)>, Unusable> {
    let Some(Json::Int(version)) = typed(data, "version", "integer") else {
        return Ok(Vec::new());
    };
    let version = *version;
    match history {
        History::Unchanged => Ok(Vec::new()),
        History::New if version != 1 => Ok(vec![(
            "version-bump",
            format!("pack.yaml: a new pack starts at version 1, not {version}"),
        )]),
        History::New => Ok(Vec::new()),
        History::Changed { name, pack_yaml } => {
            let base = base_version(pack_yaml)
                .ok_or_else(|| Unusable::new(format!("cannot read the version of {name}")))?;
            if Some(version) == base.checked_add(1) {
                Ok(Vec::new())
            } else {
                let next = base.saturating_add(1);
                Ok(vec![(
                    "version-bump",
                    format!(
                        "pack.yaml: version {version}; the pack changed since {base}, so it is {next}"
                    ),
                )])
            }
        }
    }
}

/// The integer `version` of the merge base's `pack.yaml`, if it can be read: UTF-8, without a
/// leading BOM, a YAML mapping the reader can read, holding an integer `version`.
fn base_version(bytes: &[u8]) -> Option<i64> {
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let text = std::str::from_utf8(bytes).ok()?;
    let read = yaml::read(text, "pack.yaml");
    match typed(read.value.as_ref()?, "version", "integer") {
        Some(Json::Int(version)) => Some(*version),
        _ => None,
    }
}
