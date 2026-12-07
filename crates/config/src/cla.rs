//! The `contributions.cla` settings key: the contributor licence agreement's document, its
//! versions with their sign-off lines, and the exempt logins and co-author trailers; [`Cla`]
//! describes it.

use serde_json::{Map, Value};

use crate::schema::{kind, known, mapping, string};
use crate::{Error, Path};

/// `contributions.cla`: the contributor licence agreement a pull request's contributors sign.
///
/// ```yaml
/// contributions:
///   cla:
///     document: CLA.md
///     versions:                       # oldest first
///       - version: "1.0"
///         line: I have read the mintswarm CLA 1.0 and agree to its terms.
///         published_at: "2026-12-07T00:00:00Z"
///     exempt:
///       logins: []
///       trailers: [noreply@anthropic.com]
/// ```
///
/// The loader checks it:
///
/// - `document` is a non-empty relative path with `/` separators and no `.` or `..` segment;
/// - `versions` is a non-empty list, each entry holding exactly `version`, `line` and
///   `published_at`, all strings;
/// - each `version` is non-empty and unique;
/// - each `line` is non-empty, on one line, without surrounding whitespace, and contains its
///   `version`;
/// - each `published_at` is a UTC time `YYYY-MM-DDTHH:MM:SSZ` with every field in range, and is
///   strictly later than the previous version's;
/// - `exempt` holds only `logins` and `trailers`, each a list of non-empty strings, empty when
///   absent;
/// - every other key is an error, at every level.
///
/// Whether `document` holds the newest line is checked against the file by
/// `mintswarm-runner tool check config`, with [`document_holds_line`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cla {
    document: String,
    versions: Vec<ClaVersion>,
    exempt_logins: Vec<String>,
    exempt_trailers: Vec<String>,
}

impl Cla {
    /// `document`: the agreement's path, relative to the repository root.
    pub fn document(&self) -> &str {
        &self.document
    }

    /// `versions`, oldest first; never empty.
    pub fn versions(&self) -> &[ClaVersion] {
        &self.versions
    }

    /// The newest version, the last of [`Cla::versions`].
    pub fn newest(&self) -> &ClaVersion {
        self.versions
            .last()
            .expect("the loader refuses an empty versions list")
    }

    /// `exempt.logins`, empty when absent.
    pub fn exempt_logins(&self) -> &[String] {
        &self.exempt_logins
    }

    /// `exempt.trailers`, the co-author trailer e-mails that are exempt, empty when absent.
    pub fn exempt_trailers(&self) -> &[String] {
        &self.exempt_trailers
    }
}

/// One version of the agreement under `contributions.cla.versions`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaVersion {
    version: String,
    line: String,
    published_at: String,
}

impl ClaVersion {
    /// `version`, such as `1.0`.
    pub fn version(&self) -> &str {
        &self.version
    }

    /// `line`: the sign-off line, which contains the version.
    pub fn line(&self) -> &str {
        &self.line
    }

    /// `published_at`, a UTC time `YYYY-MM-DDTHH:MM:SSZ`; such times order as text.
    pub fn published_at(&self) -> &str {
        &self.published_at
    }
}

/// Whether `text` holds `line` as a line of its own: a line of `text`, with a trailing CR
/// dropped and surrounding whitespace trimmed, equals `line`.
pub fn document_holds_line(text: &str, line: &str) -> bool {
    text.split('\n').any(|candidate| {
        candidate
            .strip_suffix('\r')
            .unwrap_or(candidate)
            .trim()
            .eq(line)
    })
}

/// Check `contributions` at `path`: `None` when it is absent, null or empty, or its `cla` is.
pub(crate) fn check_contributions(
    value: Option<&Value>,
    path: &Path,
) -> Result<Option<Cla>, Error> {
    let Some(value) = value.filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    let map = mapping(value, path)?;
    known(map, path, &["cla"])?;
    match map.get("cla") {
        None | Some(Value::Null) => Ok(None),
        Some(cla) => check_cla(cla, &path.key("cla")).map(Some),
    }
}

fn check_cla(value: &Value, path: &Path) -> Result<Cla, Error> {
    let map = mapping(value, path)?;
    known(map, path, &["document", "versions", "exempt"])?;
    let document = required(map, "document", path)?;
    check_document(document, &path.key("document"))?;
    let versions = check_versions(map.get("versions"), &path.key("versions"))?;
    let (exempt_logins, exempt_trailers) = match map.get("exempt") {
        None | Some(Value::Null) => (Vec::new(), Vec::new()),
        Some(exempt) => {
            let exempt_path = path.key("exempt");
            let exempt = mapping(exempt, &exempt_path)?;
            known(exempt, &exempt_path, &["logins", "trailers"])?;
            (
                names(exempt.get("logins"), &exempt_path.key("logins"))?,
                names(exempt.get("trailers"), &exempt_path.key("trailers"))?,
            )
        }
    };
    Ok(Cla {
        document: document.to_owned(),
        versions,
        exempt_logins,
        exempt_trailers,
    })
}

/// The string under `key`, which must be present.
fn required<'a>(map: &'a Map<String, Value>, key: &str, path: &Path) -> Result<&'a str, Error> {
    let path = path.key(key);
    match map.get(key) {
        Some(value) => string(value, &path),
        None => Err(Error::schema(&path, "is missing")),
    }
}

fn check_document(document: &str, path: &Path) -> Result<(), Error> {
    if document.is_empty() {
        return Err(Error::schema(path, "must not be empty"));
    }
    if document.starts_with('/') || document.contains('\\') {
        return Err(Error::schema(
            path,
            format!("must be a relative path with / separators, not {document:?}"),
        ));
    }
    if document
        .split('/')
        .any(|segment| matches!(segment, "" | "." | ".."))
    {
        return Err(Error::schema(
            path,
            format!("must not hold an empty, . or .. segment: {document:?}"),
        ));
    }
    Ok(())
}

fn check_versions(value: Option<&Value>, path: &Path) -> Result<Vec<ClaVersion>, Error> {
    let Some(value) = value else {
        return Err(Error::schema(path, "is missing"));
    };
    let items = value
        .as_array()
        .ok_or_else(|| Error::schema(path, format!("must be a list, not {}", kind(value))))?;
    if items.is_empty() {
        return Err(Error::schema(path, "must not be empty"));
    }
    let mut versions: Vec<ClaVersion> = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let path = path.index(index);
        let map = mapping(item, &path)?;
        known(map, &path, &["version", "line", "published_at"])?;
        let version = required(map, "version", &path)?;
        let line = required(map, "line", &path)?;
        let published_at = required(map, "published_at", &path)?;
        let version_path = path.key("version");
        if version.is_empty() {
            return Err(Error::schema(&version_path, "must not be empty"));
        }
        if versions.iter().any(|earlier| earlier.version == version) {
            return Err(Error::schema(
                &version_path,
                format!("repeats the version {version:?}"),
            ));
        }
        let line_path = path.key("line");
        if line.is_empty() {
            return Err(Error::schema(&line_path, "must not be empty"));
        }
        if line.contains(['\n', '\r']) {
            return Err(Error::schema(&line_path, "must be one line"));
        }
        if line.trim() != line {
            return Err(Error::schema(
                &line_path,
                "must not have surrounding whitespace",
            ));
        }
        if !line.contains(version) {
            return Err(Error::schema(
                &line_path,
                format!("does not contain its version {version:?}"),
            ));
        }
        let time_path = path.key("published_at");
        if !is_utc_time(published_at) {
            return Err(Error::schema(
                &time_path,
                format!("must be a UTC time YYYY-MM-DDTHH:MM:SSZ, not {published_at:?}"),
            ));
        }
        if let Some(previous) = versions.last()
            && published_at <= previous.published_at.as_str()
        {
            return Err(Error::schema(
                &time_path,
                format!(
                    "is not later than the previous version's, {:?}",
                    previous.published_at
                ),
            ));
        }
        versions.push(ClaVersion {
            version: version.to_owned(),
            line: line.to_owned(),
            published_at: published_at.to_owned(),
        });
    }
    Ok(versions)
}

/// A list of non-empty strings, empty when absent or null.
fn names(value: Option<&Value>, path: &Path) -> Result<Vec<String>, Error> {
    let items = match value {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Array(items)) => items,
        Some(other) => {
            return Err(Error::schema(
                path,
                format!("must be a list, not {}", kind(other)),
            ));
        }
    };
    items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let path = path.index(index);
            let name = string(item, &path)?;
            if name.is_empty() {
                return Err(Error::schema(&path, "must not be empty"));
            }
            Ok(name.to_owned())
        })
        .collect()
}

/// Whether `text` is `YYYY-MM-DDTHH:MM:SSZ` with every field in range, leap days included.
fn is_utc_time(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() != 20 {
        return false;
    }
    let shape_holds = bytes.iter().enumerate().all(|(at, byte)| match at {
        4 | 7 => *byte == b'-',
        10 => *byte == b'T',
        13 | 16 => *byte == b':',
        19 => *byte == b'Z',
        _ => byte.is_ascii_digit(),
    });
    if !shape_holds {
        return false;
    }
    let field = |from: usize, to: usize| -> u32 {
        bytes[from..to]
            .iter()
            .fold(0, |n, digit| n * 10 + u32::from(digit - b'0'))
    };
    let (year, month, day) = (field(0, 4), field(5, 7), field(8, 10));
    let (hour, minute, second) = (field(11, 13), field(14, 16), field(17, 19));
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    (1..=days).contains(&day) && hour < 24 && minute < 60 && second < 60
}

#[cfg(test)]
mod tests {
    use super::is_utc_time;

    #[test]
    fn utc_times_are_range_checked() {
        for good in [
            "2026-12-07T00:00:00Z",
            "2028-02-29T23:59:59Z",
            "2000-02-29T12:30:00Z",
            "2026-01-31T00:00:00Z",
        ] {
            assert!(is_utc_time(good), "{good}");
        }
        for bad in [
            "",
            "2026-12-07T00:00:00",
            "2026-12-07T00:00:00+00:00",
            "2026-12-07 00:00:00Z",
            "2026-13-01T00:00:00Z",
            "2026-00-01T00:00:00Z",
            "2026-04-31T00:00:00Z",
            "2026-02-29T00:00:00Z",
            "1900-02-29T00:00:00Z",
            "2026-12-00T00:00:00Z",
            "2026-12-07T24:00:00Z",
            "2026-12-07T00:60:00Z",
            "2026-12-07T00:00:60Z",
            "2026-1２-07T00:00:00Z",
        ] {
            assert!(!is_utc_time(bad), "{bad}");
        }
    }
}
