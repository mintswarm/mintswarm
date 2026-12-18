//! The archive reader on archives built here: a raw tar header writer gives ustar headers with
//! any name, type, size and link, pax `x` and `g` records and GNU long-name `L` records, and
//! `flate2` gzips them. Refusals are checked by their `ArchiveError` variant. Each archive is
//! read from an in-memory cursor, or from a source that fails on cue.

use std::io::{self, Cursor, Read, Seek, SeekFrom, Write as _};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use flate2::Compression;
use flate2::write::GzEncoder;
use sha2::{Digest as _, Sha256, Sha512};

use super::{Ambiguity, Archive, ArchiveError, Expected, Limits, Tar, Unsafety, check_digest};

/// The magic and version of a GNU header.
const GNU: &[u8] = b"ustar  \0";
/// The magic and version fields of a header older than both magics.
const V7: &[u8] = &[0; 8];

/// A 512-byte ustar header with a correct checksum.
fn header(name: &[u8], prefix: &[u8], kind: u8, size: u64, link: &[u8]) -> Vec<u8> {
    let mut block = vec![0u8; 512];
    block[..name.len()].copy_from_slice(name);
    block[100..108].copy_from_slice(b"0000644\0");
    block[108..116].copy_from_slice(b"0000000\0");
    block[116..124].copy_from_slice(b"0000000\0");
    block[124..136].copy_from_slice(format!("{size:011o}\0").as_bytes());
    block[136..148].copy_from_slice(b"00000000000\0");
    block[156] = kind;
    block[157..157 + link.len()].copy_from_slice(link);
    block[257..263].copy_from_slice(b"ustar\0");
    block[263..265].copy_from_slice(b"00");
    block[345..345 + prefix.len()].copy_from_slice(prefix);
    with(block, 0, b"")
}

/// `member` with `bytes` written at `at` in its header, and the checksum put right.
fn with(mut member: Vec<u8>, at: usize, bytes: &[u8]) -> Vec<u8> {
    member[at..at + bytes.len()].copy_from_slice(bytes);
    member[148..156].copy_from_slice(b"        ");
    let sum: u32 = member[..512].iter().map(|byte| u32::from(*byte)).sum();
    member[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    member
}

/// `member` with its header's magic and version replaced.
fn magic(member: Vec<u8>, magic: &[u8]) -> Vec<u8> {
    with(member, 257, magic)
}

/// `member` with its header's size field replaced.
fn sized(member: Vec<u8>, field: &[u8; 12]) -> Vec<u8> {
    with(member, 124, field)
}

/// `data` padded to whole blocks.
fn padded(data: &[u8]) -> Vec<u8> {
    let mut out = data.to_vec();
    out.resize(data.len().div_ceil(512) * 512, 0);
    out
}

/// A member of the given type with `data`, its header giving `data`'s size.
fn member(name: &str, kind: u8, data: &[u8]) -> Vec<u8> {
    let mut out = header(name.as_bytes(), b"", kind, data.len() as u64, b"");
    out.extend(padded(data));
    out
}

/// A regular file.
fn file(name: &str, data: &[u8]) -> Vec<u8> {
    member(name, b'0', data)
}

/// A directory.
fn dir(name: &str) -> Vec<u8> {
    with(member(name, b'5', b""), 100, b"0000755\0")
}

/// One pax record.
fn record(key: &str, value: &[u8]) -> Vec<u8> {
    let rest = [b" ", key.as_bytes(), b"=", value, b"\n"].concat();
    let mut length = rest.len() + 1;
    while format!("{length}").len() + rest.len() != length {
        length += 1;
    }
    [format!("{length}").as_bytes(), &rest].concat()
}

/// A pax record set of type `kind` (`x` or `g`).
fn pax(kind: u8, records: &[(&str, &str)]) -> Vec<u8> {
    let body: Vec<u8> = records
        .iter()
        .flat_map(|(key, value)| record(key, value.as_bytes()))
        .collect();
    member("pax", kind, &body)
}

/// A GNU long-name record carrying `name`.
fn long_name(name: &[u8]) -> Vec<u8> {
    let mut data = name.to_vec();
    data.push(0);
    member("././@LongLink", b'L', &data)
}

/// The members followed by the two zero blocks of the tar end.
fn tarball(members: &[Vec<u8>]) -> Vec<u8> {
    let mut out = members.concat();
    out.extend([0u8; 1024]);
    out
}

/// `data` gzipped as one member.
fn gz(data: &[u8]) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(data).unwrap();
    encoder.finish().unwrap()
}

/// The hex SHA-256 of `data`.
fn sha256(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The pnpm integrity token of `data`.
fn sha512(data: &[u8]) -> String {
    format!("sha512-{}", STANDARD.encode(Sha512::digest(data)))
}

/// Opens the gzipped bytes under their own checksum.
fn open_gz(gzipped: &[u8], top: Option<&str>, limits: &Limits) -> Result<Archive, ArchiveError> {
    Archive::open(
        Cursor::new(gzipped.to_vec()),
        &Expected::Checksum(&sha256(gzipped)),
        top,
        limits,
    )
}

/// Opens the members, with the tar end, under their own checksum and the default limits.
fn open(members: &[Vec<u8>]) -> Result<Archive, ArchiveError> {
    open_gz(&gz(&tarball(members)), None, &Limits::default())
}

/// Checks that the members are refused for `why`, naming `name`, as an npm package and, with the
/// required top directory `pkg`, as a crate.
fn assert_ambiguous(members: &[Vec<u8>], name: &str, why: Ambiguity) {
    for top in [None, Some("pkg")] {
        assert_refused(&tarball(members), top, name, why);
    }
}

/// Checks that the tar stream is refused for `why`, naming `name`.
fn assert_refused(tar: &[u8], top: Option<&str>, name: &str, why: Ambiguity) {
    assert_eq!(
        open_gz(&gz(tar), top, &Limits::default()).err(),
        Some(ArchiveError::Ambiguous {
            name: name.to_owned(),
            why,
        }),
        "top {top:?}"
    );
}

/// Opens the members as a crate whose top directory is `pkg`.
fn open_crate(members: &[Vec<u8>]) -> Result<Archive, ArchiveError> {
    open_gz(&gz(&tarball(members)), Some("pkg"), &Limits::default())
}

/// The rule an unsafe member breaks.
fn unsafety(result: Result<Archive, ArchiveError>) -> Unsafety {
    match result {
        Err(ArchiveError::Unsafe { why, .. }) => why,
        other => panic!("expected an unsafe member, got {other:?}"),
    }
}

/// A crate archive with a build script and sources.
fn crate_members() -> Vec<Vec<u8>> {
    vec![
        dir("pkg-1.0.0/"),
        file("pkg-1.0.0/Cargo.toml", b"[package]\nname = \"pkg\"\n"),
        file("pkg-1.0.0/build.rs", b"fn main() {}\n"),
        dir("pkg-1.0.0/src/"),
        file("pkg-1.0.0/src/lib.rs", b"pub mod a;\n"),
        file("pkg-1.0.0/src/a/b.rs", b"\n"),
        file("pkg-1.0.0/README.md", b"readme"),
    ]
}

#[test]
fn crate_archive_opens_and_serves_lookups() {
    let mut archive = open_gz(
        &gz(&tarball(&crate_members())),
        Some("pkg-1.0.0"),
        &Limits::default(),
    )
    .unwrap();
    assert!(archive.has("Cargo.toml").unwrap());
    assert!(!archive.has("missing.toml").unwrap());
    assert!(!archive.has("src").unwrap());
    assert_eq!(
        archive.rust_under("").unwrap(),
        ["build.rs", "src/a/b.rs", "src/lib.rs"]
    );
    assert_eq!(
        archive.rust_under("src").unwrap(),
        ["src/a/b.rs", "src/lib.rs"]
    );
    assert_eq!(archive.size("README.md"), Some(6));
    assert_eq!(archive.size("missing"), None);
    archive.load(&["src/lib.rs".to_owned()]).unwrap();
    assert_eq!(archive.read("src/lib.rs").unwrap(), b"pub mod a;\n");
    assert_eq!(
        archive.read("missing"),
        Err(ArchiveError::NoFile("missing".to_owned()))
    );
}

#[test]
fn npm_archive_opens_under_its_integrity() {
    let gzipped = gz(&tarball(&[
        file("package/package.json", b"{\"name\":\"x\"}"),
        file("package/index.js", b"module.exports = 1;\n"),
    ]));
    let integrity = sha512(&gzipped);
    let mut archive = Archive::open(
        Cursor::new(gzipped),
        &Expected::Integrity(&integrity),
        None,
        &Limits::default(),
    )
    .unwrap();
    assert!(archive.has("package.json").unwrap());
    archive.load(&["index.js".to_owned()]).unwrap();
    assert_eq!(archive.read("index.js").unwrap(), b"module.exports = 1;\n");
    assert!(archive.rust_under("").unwrap().is_empty());
}

#[test]
fn default_limits_are_prefetch_bounds() {
    assert_eq!(
        Limits::default(),
        Limits {
            total: 1024 * 1024 * 1024,
            member: 32 * 1024 * 1024,
            count: 20_000,
        }
    );
}

#[test]
fn gzip_bomb_is_refused() {
    let limits = Limits {
        total: 100_000,
        ..Limits::default()
    };
    let bomb = gz(&vec![0u8; 100_001]);
    assert_eq!(
        open_gz(&bomb, None, &limits).err(),
        Some(ArchiveError::OverTotal(100_000))
    );
    // Exactly at the bound the stream is read whole, and the zeros are an empty tar.
    let at_bound = gz(&vec![0u8; 100_000]);
    assert!(!matches!(
        open_gz(&at_bound, None, &limits),
        Err(ArchiveError::OverTotal(_))
    ));
}

#[test]
fn data_after_gzip_stream() {
    let mut gzipped = gz(&tarball(&crate_members()));
    gzipped.push(b'x');
    assert_eq!(
        open_gz(&gzipped, None, &Limits::default()).err(),
        Some(ArchiveError::DataAfterGzip)
    );
}

#[test]
fn second_gzip_member_is_refused() {
    let mut gzipped = gz(&tarball(&crate_members()));
    gzipped.extend(gz(b""));
    assert_eq!(
        open_gz(&gzipped, None, &Limits::default()).err(),
        Some(ArchiveError::DataAfterGzip)
    );
}

#[test]
fn truncated_gzip_stream_is_refused() {
    let gzipped = gz(&tarball(&crate_members()));
    let truncated = &gzipped[..gzipped.len() - 4];
    assert_eq!(
        open_gz(truncated, None, &Limits::default()).err(),
        Some(ArchiveError::Truncated)
    );
    assert_eq!(
        open_gz(b"", None, &Limits::default()).err(),
        Some(ArchiveError::Truncated)
    );
}

#[test]
fn not_gzip_is_refused() {
    assert!(matches!(
        open_gz(b"plain bytes, not gzip", None, &Limits::default()),
        Err(ArchiveError::NotGzip(_))
    ));
}

#[test]
fn data_after_tar_end() {
    let mut tar = tarball(&crate_members());
    tar.extend(b"junk");
    assert_eq!(
        open_gz(&gz(&tar), None, &Limits::default()).err(),
        Some(ArchiveError::DataAfterEnd)
    );
    // NUL padding after the end is allowed.
    let mut tar = tarball(&crate_members());
    tar.extend([0u8; 4096]);
    assert!(open_gz(&gz(&tar), None, &Limits::default()).is_ok());
}

#[test]
fn empty_tar_is_refused() {
    assert!(matches!(
        open_gz(&gz(&[0u8; 1024]), None, &Limits::default()),
        Err(ArchiveError::Unreadable(_))
    ));
}

#[test]
fn absolute_member() {
    assert_eq!(unsafety(open(&[file("/pkg/a", b"")])), Unsafety::Absolute);
    assert_eq!(unsafety(open(&[file("C:/pkg/a", b"")])), Unsafety::Absolute);
    assert_eq!(unsafety(open(&[file("c:pkg", b"")])), Unsafety::Absolute);
}

#[test]
fn dot_dot_component() {
    assert_eq!(
        unsafety(open(&[dir("pkg/"), file("pkg/../evil", b"")])),
        Unsafety::Component
    );
}

/// Checks that the members give `error`, as an npm package and, with the required top directory
/// `pkg`, as a crate.
fn assert_error(members: &[Vec<u8>], error: &ArchiveError) {
    for (result, top) in [(open(members), None), (open_crate(members), Some("pkg"))] {
        assert_eq!(result.err().as_ref(), Some(error), "top {top:?}");
    }
}

/// Checks that the members are refused as unsafe for `why`, naming `name`, as an npm package and
/// as a crate.
fn assert_unsafe(members: &[Vec<u8>], name: &str, why: Unsafety) {
    let name = name.to_owned();
    assert_error(members, &ArchiveError::Unsafe { name, why });
}

/// Checks that the members are refused as a collision of `name` with the earlier path `other`, as
/// an npm package and as a crate.
fn assert_collision(members: &[Vec<u8>], name: &str, other: &str) {
    let (name, other) = (name.to_owned(), other.to_owned());
    assert_error(members, &ArchiveError::Collision { name, other });
}

#[test]
fn misplaced_dot_is_refused() {
    for (entry, name) in [
        (file("./pkg/a", b"x"), "./pkg/a"),
        (file("./a", b"x"), "./a"),
        (file("pkg/.", b"x"), "pkg/."),
        (file("pkg/a/.", b"x"), "pkg/a/."),
        (dir("./"), "."),
        (dir("./pkg/"), "./pkg"),
    ] {
        assert_unsafe(&[dir("pkg/"), entry], name, Unsafety::Dot);
    }
    // In a name of its own, before any other member.
    assert_unsafe(&[file("./pkg/a", b"x")], "./pkg/a", Unsafety::Dot);
    assert_eq!(
        Unsafety::Dot.to_string(),
        "a '.' component at the start, or at the end of a file's name"
    );
    assert_eq!(Unsafety::Component.to_string(), "a '..' or empty component");
}

#[test]
fn dot_names_the_top_directory() {
    for top in [dir("pkg/./"), dir("pkg/.")] {
        for members in [
            vec![top.clone()],
            vec![dir("pkg/"), top.clone(), file("pkg/a", b"x")],
        ] {
            for archive in [open(&members), open_crate(&members)] {
                let archive = archive.unwrap();
                let files: Vec<&str> = archive.index.files.keys().map(String::as_str).collect();
                let expected: &[&str] = if members.len() == 1 { &[] } else { &["a"] };
                assert_eq!(files, expected);
                assert_eq!(archive.has(""), Ok(false));
                assert_eq!(archive.has("."), Ok(false));
            }
        }
    }
}

#[test]
fn other_rules_hold_beside_a_dot() {
    for (entry, name, why) in [
        (file("pkg/./../e", b""), "pkg/./../e", Unsafety::Component),
        (file("./../e", b""), "./../e", Unsafety::Component),
        (file("pkg/.//a", b""), "pkg/.//a", Unsafety::Component),
        (file("pkg/./a/", b""), "pkg/./a/", Unsafety::Component),
        (file("/./pkg/a", b""), "/./pkg/a", Unsafety::Absolute),
        (file("C:/./a", b""), "C:/./a", Unsafety::Absolute),
        (file("pkg/./a\\b", b""), "pkg/./a\\b", Unsafety::Backslash),
        (
            header(b"pkg/./l", b"", b'1', 0, b"pkg/a"),
            "pkg/./l",
            Unsafety::Link,
        ),
        (
            header(b"pkg/./l", b"", b'2', 0, b"/etc/passwd"),
            "pkg/./l",
            Unsafety::Link,
        ),
        (member("pkg/./l", b'6', b""), "pkg/./l", Unsafety::Type),
    ] {
        assert_unsafe(&[dir("pkg/"), file("pkg/a", b"x"), entry], name, why);
    }
}

#[test]
fn one_reading_rules_hold_beside_a_dot() {
    assert_ambiguous(
        &[dir("pkg/"), member("pkg/./d/", 0, b"")],
        "pkg/./d/",
        Ambiguity::NulDirectory,
    );
    let prefixed = magic(header(b"pkg/./x.js", b"pkg/.", b'0', 0, b""), GNU);
    assert_ambiguous(&[dir("pkg/"), prefixed], "pkg/./x.js", Ambiguity::Prefix);
    for extension in [pax(b'x', &[("path", "pkg/./f/")]), long_name(b"pkg/./f/")] {
        assert_ambiguous(
            &[dir("pkg/"), extension, file("pkg/f", b"data")],
            "pkg/./f/",
            Ambiguity::FileSlash,
        );
    }
    let repeated = pax(b'x', &[("path", "pkg/./a.js"), ("path", "pkg/a.js")]);
    assert_ambiguous(
        &describing(&[repeated], b""),
        "pkg/short",
        Ambiguity::RepeatedPath,
    );
    let two = [pax(b'x', &[("path", "pkg/./one")]), long_name(b"pkg/./one")];
    assert_ambiguous(
        &describing(&two, b"data"),
        "pkg/./one",
        Ambiguity::TwoExtensions,
    );
    for name in ["pkg/./__proto__", "pkg/././__proto__"] {
        assert_ambiguous(&[dir("pkg/"), file(name, b"")], name, Ambiguity::Proto);
    }
    for (paths, last) in [
        (["./f", "f/index.js"], "f/index.js"),
        (["f/./index.js", "./f"], "./f"),
        (["f", "f/./index.js"], "f/./index.js"),
    ] {
        let members: Vec<Vec<u8>> = paths
            .iter()
            .map(|path| file(&format!("pkg/{path}"), b""))
            .collect();
        assert_ambiguous(
            &members,
            &format!("pkg/{last}"),
            Ambiguity::FileAndDirectory,
        );
    }
    assert_ambiguous(
        &[file("pkg/Src/a.js", b""), file("pkg/./src/b.js", b"")],
        "pkg/./src/b.js",
        Ambiguity::DirectorySpelling,
    );
    assert_ambiguous(
        &[file("pkg/./src/b.js", b""), dir("pkg/Src/./")],
        "pkg/Src/.",
        Ambiguity::DirectorySpelling,
    );
    // The rules only Cargo needs.
    let members = [dir("pkg/"), file("pkg/./.cargo-ok", b"x")];
    assert_refused(
        &tarball(&members),
        Some("pkg"),
        "pkg/./.cargo-ok",
        Ambiguity::CargoOk,
    );
    assert!(open(&members).is_ok());
    let members = [
        dir("pkg/"),
        with(dir("pkg/./d/"), 100, b"0000555\0"),
        file("pkg/d/a", b""),
    ];
    assert_refused(
        &tarball(&members),
        Some("pkg"),
        "pkg/./d",
        Ambiguity::DirectoryMode,
    );
    assert!(open(&members).is_ok());
}

#[test]
fn collisions_hold_beside_a_dot() {
    for data in [&b"same"[..], b""] {
        for (members, name) in [
            (
                vec![file("pkg/./A.rs", data), file("pkg/a.rs", data)],
                "pkg/a.rs",
            ),
            (
                vec![file("pkg/A.rs", data), file("pkg/./a.rs", data)],
                "pkg/./a.rs",
            ),
            (
                vec![file("pkg/./\u{e9}", data), file("pkg/e\u{301}", data)],
                "pkg/e\u{301}",
            ),
            (
                vec![file("pkg/\u{e9}", data), file("pkg/./e\u{301}", data)],
                "pkg/./e\u{301}",
            ),
            (vec![file("pkg/./a", data), dir("pkg/a/")], "pkg/a"),
            (vec![file("pkg/a", data), dir("pkg/a/./")], "pkg/a/."),
            (vec![dir("pkg/./a/"), file("pkg/a", data)], "pkg/a"),
            (vec![dir("pkg/a/"), file("pkg/./a", data)], "pkg/./a"),
        ] {
            let mut all = vec![dir("pkg/")];
            all.extend(members);
            assert!(
                matches!(open_crate(&all), Err(ArchiveError::Collision { .. })),
                "{name}"
            );
            match open(&all) {
                Err(ArchiveError::Collision { name: found, other }) => {
                    assert_eq!(found, name);
                    assert!(!other.split('/').any(|part| part == "."), "{other}");
                }
                other => panic!("expected a collision, got {other:?}"),
            }
        }
    }
    // The name as the archive spells it, and the earlier path without its `.`.
    assert_collision(
        &[
            dir("pkg/"),
            file("pkg/./Src/./A.rs", b"x"),
            file("pkg/src/././a.rs", b"x"),
        ],
        "pkg/src/././a.rs",
        "Src/A.rs",
    );
    assert_error(
        &[dir("pkg/"), file("pkg/a", b""), file("other/./b", b"")],
        &ArchiveError::OutsideTop {
            name: "other/./b".to_owned(),
            top: "pkg/".to_owned(),
        },
    );
}

#[test]
fn different_repeated_file_is_refused() {
    let cases: [&[&[u8]]; 5] = [
        &[b"abc", b"abd"],
        &[b"abc", b"abcd"],
        &[b"abc", b""],
        &[b"", b"abc"],
        &[b"abc", b"abc", b"abx"],
    ];
    // The manifests are kept as the walk reads them, and every other file is skipped.
    for path in ["a.js", "package.json", "Cargo.toml"] {
        for copies in cases {
            let mut members = vec![dir("pkg/")];
            let names = [
                format!("pkg/./{path}"),
                format!("pkg/{path}"),
                format!("pkg/././{path}"),
            ];
            members.extend(
                names
                    .iter()
                    .zip(copies)
                    .map(|(name, data)| file(name, data)),
            );
            let last = &names[copies.len() - 1];
            assert_collision(&members, last, path);
        }
    }
}

#[test]
fn manifest_repeat_over_the_member_bound_is_refused() {
    // One copy is kept and the other, over the bound, is skipped.
    let limits = Limits {
        member: 4,
        ..Limits::default()
    };
    for path in ["package.json", "Cargo.toml"] {
        let name = format!("pkg/./{path}");
        for copies in [[&b"abc"[..], b"abcdef"], [b"abcdef", b"abc"]] {
            let members = [
                dir("pkg/"),
                file(&format!("pkg/{path}"), copies[0]),
                file(&name, copies[1]),
            ];
            for top in [None, Some("pkg")] {
                assert_eq!(
                    open_gz(&gz(&tarball(&members)), top, &limits).err(),
                    Some(ArchiveError::Collision {
                        name: name.clone(),
                        other: path.to_owned(),
                    }),
                    "{path} {top:?}"
                );
            }
        }
    }
}

#[test]
fn identical_manifest_repeat_is_served_once() {
    for path in ["package.json", "Cargo.toml"] {
        let members = [
            dir("pkg/"),
            file(&format!("pkg/{path}"), b"same"),
            file(&format!("pkg/./{path}"), b"same"),
            file(&format!("pkg/{path}"), b"same"),
        ];
        for top in [None, Some("pkg")] {
            let archive = open_gz(&gz(&tarball(&members)), top, &Limits::default())
                .unwrap_or_else(|error| panic!("{path} {top:?}: {error}"));
            let files: Vec<&String> = archive.index.files.keys().collect();
            assert_eq!(files, [path], "{path} {top:?}");
            // Kept by the walk, so served without a load.
            assert_eq!(archive.read(path), Ok(&b"same"[..]), "{path} {top:?}");
        }
    }
}

#[test]
fn repeated_files_count_towards_the_limits() {
    let once = [dir("pkg/"), file("pkg/a.js", b"same")];
    let repeated = [
        dir("pkg/"),
        file("pkg/a.js", b"same"),
        file("pkg/./a.js", b"same"),
        file("pkg/a.js", b"same"),
    ];
    let count = Limits {
        count: 3,
        ..Limits::default()
    };
    assert!(open_gz(&gz(&tarball(&repeated[..3])), None, &count).is_ok());
    assert_eq!(
        open_gz(&gz(&tarball(&repeated)), None, &count).err(),
        Some(ArchiveError::TooManyMembers(3))
    );
    let total = Limits {
        total: tarball(&repeated).len() as u64 - 1,
        ..Limits::default()
    };
    assert!(open_gz(&gz(&tarball(&once)), None, &total).is_ok());
    assert_eq!(
        open_gz(&gz(&tarball(&repeated)), None, &total).err(),
        Some(ArchiveError::OverTotal(total.total))
    );
    let member = Limits {
        member: 1_000,
        ..Limits::default()
    };
    let big = [
        dir("pkg/"),
        file("pkg/big", &[b'x'; 1_001]),
        file("pkg/./big", &[b'x'; 1_001]),
    ];
    let archive = open_gz(&gz(&tarball(&big)), None, &member).unwrap();
    assert_eq!(
        archive.read("big"),
        Err(ArchiveError::OverMemberCap {
            path: "big".to_owned(),
            cap: 1_000,
        })
    );
}

#[test]
fn repeated_file_past_the_end_is_refused() {
    let past = sized(file("pkg/./a", b"x"), b"00000010000\0");
    assert_error(
        &[dir("pkg/"), file("pkg/a", b"x"), past],
        &ArchiveError::Unreadable("member \"pkg/./a\" lies past the end".to_owned()),
    );
}

#[test]
fn case_only_lookup_gives_the_path_without_a_dot() {
    let archive = open(&[dir("pkg/"), file("pkg/./Src/lib.rs", b"")]).unwrap();
    assert_eq!(archive.has("Src/lib.rs"), Ok(true));
    assert_eq!(
        archive.has("src/lib.rs"),
        Err(ArchiveError::CaseOnly {
            other: "Src/lib.rs".to_owned(),
            path: "src/lib.rs".to_owned(),
        })
    );
    assert_eq!(
        archive.rust_under("src"),
        Err(ArchiveError::CaseOnly {
            other: "Src/lib.rs".to_owned(),
            path: "src/".to_owned(),
        })
    );
    assert_eq!(archive.rust_under("Src").unwrap(), ["Src/lib.rs"]);
}

#[test]
fn empty_component() {
    assert_eq!(
        unsafety(open(&[dir("pkg/"), file("pkg//a", b"")])),
        Unsafety::Component
    );
    // A regular member keeps its trailing `/`, which leaves an empty component.
    assert_eq!(
        unsafety(open(&[dir("pkg/"), file("pkg/a/", b"")])),
        Unsafety::Component
    );
    // A GNU long name of a directory loses one trailing `/` only.
    let mut long = long_name(b"pkg/d//");
    long.extend(dir("pkg/d"));
    assert_eq!(unsafety(open(&[dir("pkg/"), long])), Unsafety::Component);
}

#[test]
fn backslash() {
    assert_eq!(
        unsafety(open(&[dir("pkg/"), file("pkg/a\\b", b"")])),
        Unsafety::Backslash
    );
}

#[test]
fn symlink() {
    let link = header(b"pkg/link", b"", b'2', 0, b"/etc/passwd");
    assert_eq!(unsafety(open(&[dir("pkg/"), link])), Unsafety::Link);
}

#[test]
fn hard_link() {
    let link = header(b"pkg/link", b"", b'1', 0, b"pkg/a");
    assert_eq!(
        unsafety(open(&[dir("pkg/"), file("pkg/a", b"x"), link])),
        Unsafety::Link
    );
}

#[test]
fn fifo_member() {
    assert_eq!(
        unsafety(open(&[dir("pkg/"), member("pkg/fifo", b'6', b"")])),
        Unsafety::Type
    );
    assert_eq!(
        unsafety(open(&[dir("pkg/"), member("pkg/dev", b'3', b"")])),
        Unsafety::Type
    );
}

#[test]
fn folded_collision() {
    let nfc = open(&[
        dir("pkg/"),
        file("pkg/\u{e9}", b""),
        file("pkg/e\u{301}", b""),
    ]);
    assert!(matches!(nfc, Err(ArchiveError::Collision { .. })));
    let case = open(&[dir("pkg/"), file("pkg/A.rs", b""), file("pkg/a.rs", b"")]);
    assert!(matches!(case, Err(ArchiveError::Collision { .. })));
}

#[test]
fn full_case_folding_collides_sharp_s() {
    let result = open(&[
        dir("pkg/"),
        file("pkg/stra\u{df}e", b""),
        file("pkg/strasse", b""),
    ]);
    assert!(matches!(result, Err(ArchiveError::Collision { .. })));
}

#[test]
fn outside_top_directory() {
    let other = open(&[dir("pkg/"), file("pkg/a", b""), file("other/b", b"")]);
    assert!(matches!(other, Err(ArchiveError::OutsideTop { .. })));
    let given = open_gz(
        &gz(&tarball(&[dir("pkg/"), file("pkg/a", b"")])),
        Some("expected"),
        &Limits::default(),
    );
    assert!(matches!(given, Err(ArchiveError::OutsideTop { .. })));
    // The top entry itself must be a directory.
    let top_file = open(&[file("pkg", b"")]);
    assert!(matches!(top_file, Err(ArchiveError::OutsideTop { .. })));
}

#[test]
fn case_only_lookup() {
    let archive = open(&[
        dir("pkg/"),
        file("pkg/Cargo.toml", b""),
        file("pkg/Src/lib.rs", b""),
    ])
    .unwrap();
    assert!(matches!(
        archive.has("cargo.toml"),
        Err(ArchiveError::CaseOnly { .. })
    ));
    assert!(matches!(
        archive.rust_under("src"),
        Err(ArchiveError::CaseOnly { .. })
    ));
    assert_eq!(archive.rust_under("Src").unwrap(), ["Src/lib.rs"]);
}

#[test]
fn member_count_exceeded() {
    let limits = Limits {
        count: 10,
        ..Limits::default()
    };
    let mut members = vec![dir("pkg/")];
    members.extend((0..10).map(|n| file(&format!("pkg/{n}"), b"")));
    assert_eq!(
        open_gz(&gz(&tarball(&members)), None, &limits).err(),
        Some(ArchiveError::TooManyMembers(10))
    );
    members.pop();
    assert!(open_gz(&gz(&tarball(&members)), None, &limits).is_ok());
}

#[test]
fn member_over_cap() {
    let limits = Limits {
        member: 1_000,
        ..Limits::default()
    };
    let gzipped = gz(&tarball(&[
        dir("pkg/"),
        file("pkg/big", &[b'x'; 1_001]),
        file("pkg/small", &[b'x'; 1_000]),
    ]));
    let mut archive = open_gz(&gzipped, None, &limits).unwrap();
    let over = || ArchiveError::OverMemberCap {
        path: "big".to_owned(),
        cap: 1_000,
    };
    assert_eq!(archive.read("big"), Err(over()));
    assert_eq!(
        archive.load(&["small".to_owned(), "big".to_owned()]),
        Err(over())
    );
    assert_eq!(
        archive.read("small"),
        Err(ArchiveError::NotLoaded("small".to_owned()))
    );
    archive.load(&["small".to_owned()]).unwrap();
    assert_eq!(archive.read("small").unwrap().len(), 1_000);
}

#[test]
fn checksum_mismatch_refused_before_gunzip() {
    let result = Archive::open(
        Cursor::new(b"not gzip at all"),
        &Expected::Checksum(&sha256(b"something else")),
        None,
        &Limits::default(),
    );
    assert_eq!(result.err(), Some(ArchiveError::ChecksumMismatch));
}

#[test]
fn integrity_mismatch_refused_before_gunzip() {
    let integrity = sha512(b"something else");
    let result = Archive::open(
        Cursor::new(b"not gzip at all"),
        &Expected::Integrity(&integrity),
        None,
        &Limits::default(),
    );
    assert_eq!(result.err(), Some(ArchiveError::IntegrityMismatch));
}

#[test]
fn checksum_match_opens() {
    let gzipped = gz(&tarball(&crate_members()));
    let checksum = sha256(&gzipped);
    assert!(
        Archive::open(
            Cursor::new(gzipped),
            &Expected::Checksum(&checksum),
            None,
            &Limits::default()
        )
        .is_ok()
    );
}

#[test]
fn uppercase_checksum_passes() {
    let data = b"bytes";
    let upper = sha256(data).to_ascii_uppercase();
    assert_eq!(check_digest(&data[..], &Expected::Checksum(&upper)), Ok(()));
}

#[test]
fn integrity_match_opens() {
    let gzipped = gz(&tarball(&crate_members()));
    let integrity = format!(
        "sha256-abcd {} sha512-!!notbase64!! {}",
        sha512(b"other"),
        sha512(&gzipped)
    );
    assert!(
        Archive::open(
            Cursor::new(gzipped),
            &Expected::Integrity(&integrity),
            None,
            &Limits::default()
        )
        .is_ok()
    );
}

#[test]
fn integrity_without_sha512_is_refused() {
    let integrity = "sha256-AAAA sha1-AAAA";
    assert_eq!(
        check_digest(&b"bytes"[..], &Expected::Integrity(integrity)),
        Err(ArchiveError::NoSha512)
    );
}

#[test]
fn git_archive_directory_entries_open() {
    let archive = open(&[dir("pkg/"), dir("pkg/src/"), file("pkg/src/lib.rs", b"")]).unwrap();
    assert_eq!(archive.rust_under("").unwrap(), ["src/lib.rs"]);
    assert_eq!(archive.size("src"), None);
}

#[test]
fn ustar_prefix_is_joined() {
    let long = header(b"lib.rs", b"pkg/src", b'0', 0, b"");
    let archive = open(&[dir("pkg/"), long]).unwrap();
    assert!(archive.has("src/lib.rs").unwrap());
}

#[test]
fn repeated_directory_is_allowed() {
    assert!(open(&[dir("pkg/"), dir("pkg/src/"), dir("pkg/src/")]).is_ok());
}

#[test]
fn file_then_directory_of_same_path() {
    for members in [
        [dir("pkg/"), file("pkg/a", b"x"), dir("pkg/a/")],
        [dir("pkg/"), dir("pkg/a/"), file("pkg/a", b"x")],
    ] {
        assert!(matches!(
            open(&members),
            Err(ArchiveError::Collision { .. })
        ));
    }
}

#[test]
fn pax_path_is_honoured_and_checked() {
    let long = format!("pkg/{}/lib.rs", "d".repeat(150));
    let mut entry = pax(b'x', &[("path", &long)]);
    entry.extend(file("pkg/short", b"x"));
    let archive = open(&[dir("pkg/"), entry]).unwrap();
    assert!(archive.has(&long["pkg/".len()..]).unwrap());
    assert!(!archive.has("short").unwrap());

    let mut evil = pax(b'x', &[("path", "pkg/../evil")]);
    evil.extend(file("pkg/fine", b""));
    assert_eq!(unsafety(open(&[dir("pkg/"), evil])), Unsafety::Component);
}

#[test]
fn gnu_long_name_is_honoured() {
    let long = format!("pkg/{}.rs", "n".repeat(120));
    let mut entry = long_name(long.as_bytes());
    entry.extend(file("pkg/short", b""));
    let archive = open(&[dir("pkg/"), entry]).unwrap();
    assert!(archive.has(&long["pkg/".len()..]).unwrap());
}

#[test]
fn pax_global_header_is_skipped_unless_it_sets_a_name_or_size() {
    let limits = Limits {
        count: 2,
        ..Limits::default()
    };
    let comment = pax(b'g', &[("comment", "0123456789abcdef")]);
    let gzipped = gz(&tarball(&[comment, dir("pkg/"), file("pkg/a", b"")]));
    assert!(open_gz(&gzipped, None, &limits).is_ok());

    for (key, value) in [
        ("path", "pkg/evil"),
        ("linkpath", "pkg/evil"),
        ("size", "5"),
    ] {
        let global = with(pax(b'g', &[(key, value)]), 0, b"global");
        let error = open(&[global, dir("pkg/")]).unwrap_err();
        assert_eq!(
            error,
            ArchiveError::GlobalHeader {
                name: "global".to_owned(),
                key: key.to_owned(),
            }
        );
        assert_eq!(
            error.to_string(),
            format!("archive has a pax global header \"global\" that sets \"{key}\"")
        );
    }
}

#[test]
fn non_utf8_name_is_refused() {
    let entry = header(b"pkg/\xff", b"", b'0', 0, b"");
    assert_eq!(
        open(&[dir("pkg/"), entry]).err(),
        Some(ArchiveError::NotUtf8 {
            name: "pkg/\u{fffd}".to_owned()
        })
    );
}

/// The module's source runs no process and reads no file. `dependencies.rs` is not scanned: it
/// only declares the modules, and its doc names the scripts the tools port.
#[test]
fn sources_run_nothing_and_read_no_files() {
    let sources = [include_str!("../../archive.rs")];
    let forbidden = [
        "std::process",
        "Command",
        "std::fs",
        "File::",
        concat!(".mintswarm", "/dogfood"),
    ];
    for source in sources {
        for needle in forbidden {
            assert!(!source.contains(needle), "the sources name {needle}");
        }
    }
}

#[test]
fn directory_with_data_is_refused() {
    let result = open(&[dir("pkg/"), member("pkg/d", b'5', b"hidden")]);
    assert!(matches!(result, Err(ArchiveError::Unreadable(_))));
}

#[test]
fn canonical_caseless_collision() {
    // U+0390 folds to a sequence that is not NFC; only folding the NFD form meets U+03AA U+0301.
    let result = open(&[
        dir("pkg/"),
        file("pkg/\u{390}.rs", b""),
        file("pkg/\u{3aa}\u{301}.rs", b""),
    ]);
    assert!(matches!(result, Err(ArchiveError::Collision { .. })));
    let archive = open(&[dir("pkg/"), file("pkg/\u{390}.rs", b"")]).unwrap();
    assert!(matches!(
        archive.has("\u{3aa}\u{301}.rs"),
        Err(ArchiveError::CaseOnly { .. })
    ));
}

#[test]
fn lone_pax_global_header_is_refused() {
    let result = open(&[pax(b'g', &[("comment", "c")])]);
    assert_eq!(
        result.err(),
        Some(ArchiveError::Unreadable("empty file".to_owned()))
    );
}

#[test]
fn pax_record_before_global_header_is_refused() {
    let mut entry = pax(b'x', &[("comment", "c")]);
    entry.extend(pax(b'g', &[("comment", "c")]));
    assert_refused(
        &tarball(&[entry, dir("pkg/"), file("pkg/a", b"")]),
        None,
        "pax",
        Ambiguity::Dangling,
    );
}

#[test]
fn gnu_long_name_before_global_header_is_refused() {
    let mut entry = long_name(b"pkg/long");
    entry.extend(pax(b'g', &[("comment", "c")]));
    assert_refused(
        &tarball(&[entry, dir("pkg/"), file("pkg/a", b"")]),
        None,
        "pkg/long",
        Ambiguity::Dangling,
    );
}

/// How many bytes the tar stream of `gzipped` gives under `total`, and how it finishes.
fn unpack(gzipped: &[u8], total: u64) -> (usize, Result<(), ArchiveError>) {
    let mut packed = gzipped;
    let mut tar = Tar::new(&mut packed, total);
    let length = tar.skip(usize::MAX);
    (length, tar.finish())
}

#[test]
fn the_stream_is_unpacked_up_to_its_bound() {
    let total = 300_000;
    assert_eq!(unpack(&gz(&vec![0u8; 300_000]), total), (300_000, Ok(())));
    let (length, finished) = unpack(&gz(&vec![0u8; 300_001]), total);
    assert!(length <= 300_000, "{length}");
    assert_eq!(finished, Err(ArchiveError::OverTotal(total)));
}

/// The directory `pkg/`, then `extensions`, then the file `pkg/short` with `data`.
fn describing(extensions: &[Vec<u8>], data: &[u8]) -> Vec<Vec<u8>> {
    let mut members = vec![dir("pkg/")];
    members.extend_from_slice(extensions);
    members.push(file("pkg/short", data));
    members
}

/// An `x` header with this data as it is.
fn raw_pax(data: &[u8]) -> Vec<u8> {
    member("pax", b'x', data)
}

#[test]
fn prefix_without_ustar_magic_is_refused() {
    for prefix in [&b"pkg/lib"[..], b"pkg"] {
        for other in [GNU, V7, b"ustar\0\0\0", b"tar     "] {
            let entry = magic(header(b"pkg/x.js", prefix, b'0', 0, b""), other);
            assert_ambiguous(&[dir("pkg/"), entry], "pkg/x.js", Ambiguity::Prefix);
        }
        let extension = with(pax(b'x', &[("path", "pkg/a")]), 345, prefix);
        assert_ambiguous(
            &describing(&[magic(extension, GNU)], b""),
            "pax",
            Ambiguity::Prefix,
        );
    }
}

#[test]
fn nul_type_whose_name_field_ends_in_a_slash_is_refused() {
    let entry = || member("pkg/d/", 0, b"");
    let why = Ambiguity::NulDirectory;
    assert_ambiguous(&[dir("pkg/"), entry()], "pkg/d/", why);
    assert_ambiguous(&[dir("pkg/"), magic(entry(), V7)], "pkg/d/", why);
    for extension in [pax(b'x', &[("path", "pkg/a.js")]), long_name(b"pkg/a.js")] {
        assert_ambiguous(
            &[dir("pkg/"), file("pkg/b.js", b"x"), extension, entry()],
            "pkg/a.js",
            why,
        );
    }
}

#[test]
fn file_name_that_ends_in_a_slash_is_refused() {
    for name in ["pkg/f/", "pkg/f//"] {
        for extension in [pax(b'x', &[("path", name)]), long_name(name.as_bytes())] {
            for kind in [b'0', 0] {
                let members = [
                    dir("pkg/"),
                    extension.clone(),
                    member("pkg/f", kind, b"data"),
                ];
                assert_ambiguous(&members, name, Ambiguity::FileSlash);
            }
        }
    }
}

#[test]
fn repeated_pax_path_is_refused() {
    for second in ["pkg/b.js", "pkg/a.js"] {
        let extension = pax(b'x', &[("path", "pkg/a.js"), ("path", second)]);
        assert_ambiguous(
            &describing(&[extension], b""),
            "pkg/short",
            Ambiguity::RepeatedPath,
        );
    }
}

#[test]
fn repeated_pax_size_is_refused() {
    for second in ["5", "4"] {
        let extension = pax(b'x', &[("size", "4"), ("size", second)]);
        assert_ambiguous(
            &describing(&[extension], b"data"),
            "pkg/short",
            Ambiguity::RepeatedSize,
        );
    }
}

#[test]
fn file_that_is_also_a_directory_is_refused() {
    // The sets of three pin the key order: names with a `.` or `-` sort before `/`.
    for (paths, last) in [
        (&["f", "f/index.js"][..], "f/index.js"),
        (&["f/index.js", "f"], "f"),
        (&["F", "f/index.js"], "f/index.js"),
        (&["f/index.js", "F"], "F"),
        (&["f", "f.js", "f/index.js"], "f/index.js"),
        (&["f.js", "f/index.js", "f"], "f"),
        (&["f", "f-a", "f a", "f/a/b/c"], "f/a/b/c"),
        (&["f-a", "f/a/b/c", "f a", "f/a"], "f/a"),
    ] {
        let members: Vec<Vec<u8>> = paths
            .iter()
            .map(|path| file(&format!("pkg/{path}"), b""))
            .collect();
        assert_ambiguous(
            &members,
            &format!("pkg/{last}"),
            Ambiguity::FileAndDirectory,
        );
    }
    // An explicit directory under a file.
    assert_ambiguous(
        &[file("pkg/f", b""), dir("pkg/f/d/")],
        "pkg/f/d",
        Ambiguity::FileAndDirectory,
    );
}

#[test]
fn two_extension_headers_before_a_member_are_refused() {
    let path = |name| pax(b'x', &[("path", name)]);
    for (extensions, name) in [
        ([path("pkg/one"), long_name(b"pkg/two")], "pkg/one"),
        ([long_name(b"pkg/two"), path("pkg/one")], "pkg/two"),
        ([path("pkg/one"), long_name(b"pkg/one")], "pkg/one"),
        ([long_name(b"pkg/one"), path("pkg/one")], "pkg/one"),
        ([path("pkg/one"), path("pkg/one")], "pkg/one"),
        ([long_name(b"pkg/one"), long_name(b"pkg/two")], "pkg/one"),
        (
            [pax(b'x', &[("size", "4")]), long_name(b"pkg/abcdef.js")],
            "././@LongLink",
        ),
        (
            [long_name(b"pkg/abcdef.js"), pax(b'x', &[("size", "4")])],
            "pkg/abcdef.js",
        ),
    ] {
        assert_ambiguous(
            &describing(&extensions, b"data"),
            name,
            Ambiguity::TwoExtensions,
        );
    }
}

#[test]
fn extension_header_before_the_end_is_refused() {
    for (extension, name) in [
        (pax(b'x', &[("path", "pkg/b")]), "pkg/b"),
        (pax(b'x', &[("mtime", "1")]), "pax"),
        (long_name(b"pkg/b"), "pkg/b"),
    ] {
        assert_ambiguous(
            &[dir("pkg/"), file("pkg/a", b""), extension],
            name,
            Ambiguity::Dangling,
        );
    }
}

#[test]
fn pax_record_whose_length_does_not_fit_is_refused() {
    for data in [
        // 17 is the right length; each other spelling of it fits its own record but for the fault.
        &b"16 path=pkg/a.js\n"[..],
        b"18 path=pkg/a.js\n",
        b"99 path=pkg/a.js\n",
        b"018 path=pkg/a.js\n",
        b"+18 path=pkg/a.js\n",
        b" 18 path=pkg/a.js\n",
        b"17\tpath=pkg/a.js\n",
        b"17path=pkg/a.js\n\n",
        b"0 path=pkg/a.js\n",
        b"path=pkg/a.js\n",
        b"16 path=pkg/a.js",
        b"99999999999999999999999 path=pkg/a.js\n",
        b"2 ",
        b"3 \n",
        b"8 a=bcd\n\0",
        b"8 a=bcd\n\n",
        b"\n",
    ] {
        // "3 \n" is framed, but has no key.
        let why = if data == b"3 \n" {
            Ambiguity::PaxKey
        } else {
            Ambiguity::PaxFrame
        };
        assert_ambiguous(&describing(&[raw_pax(data)], b""), "pkg/short", why);
        let mut global = member("global", b'g', data);
        global.extend(dir("pkg/"));
        assert_refused(&tarball(&[global]), None, "global", why);
    }
}

#[test]
fn pax_record_without_a_key_is_refused() {
    for data in [&b"8 pathX\n"[..], b"8 sizeX\n", b"5 =a\n"] {
        assert_ambiguous(
            &describing(&[raw_pax(data)], b""),
            "pkg/short",
            Ambiguity::PaxKey,
        );
    }
}

#[test]
fn newline_that_could_end_a_pax_record_is_refused() {
    let path = record("path", b"pkg/b.txt");
    let inner = &path[..path.len() - 1];
    for data in [
        record("comment", &[b"x\n", inner].concat()),
        record("comment", &[b"x\n+", inner].concat()),
        [record("comment", b"x\n"), path.clone()].concat(),
        [record("comment", b"x\n"), record("size", b"0")].concat(),
        record("comment", b"x\n\ny"),
        record("path", b"pkg/b\nc.txt"),
        record("size", b"0\n1"),
        record("com\nment", b"x"),
    ] {
        assert_ambiguous(
            &describing(&[raw_pax(&data)], b""),
            "pkg/short",
            Ambiguity::PaxNewline,
        );
    }
    // A global header's record may hold none at all.
    let global = member("global", b'g', &record("comment", b"h\nk"));
    assert_refused(
        &tarball(&[global, dir("pkg/")]),
        None,
        "global",
        Ambiguity::PaxNewline,
    );
}

#[test]
fn pax_size_that_is_not_a_plain_number_is_refused() {
    for size in [
        "3x",
        "4x",
        "+4",
        "-4",
        " 4",
        "4 ",
        "0x4",
        "4.0",
        "",
        "18446744073709551616",
    ] {
        assert_ambiguous(
            &describing(&[pax(b'x', &[("size", size)])], b"data"),
            "pkg/short",
            Ambiguity::PaxSize,
        );
    }
}

#[test]
fn pax_size_that_differs_from_the_header_is_refused() {
    for (size, data) in [("3", &b"hello"[..]), ("5", b""), ("0", b"hello")] {
        assert_ambiguous(
            &describing(&[pax(b'x', &[("size", size)])], data),
            "pkg/short",
            Ambiguity::SizeDiffers,
        );
    }
}

#[test]
fn header_number_that_is_not_plain_octal_is_refused() {
    let data = header(b"pkg/a2.js", b"", b'0', 0, b"");
    let entry = || file("pkg/a.js", &data);
    for size in [
        b"\x80\0\0\0\0\0\0\0\0\0\x02\0",
        b"\t0000001000\0",
        b"000000001000",
        b"+0000001000\0",
        b"0x000001000\0",
        b"00000001008\0",
        b"1000\x000000000",
        b"\x0000000001000",
        b"            ",
        &[0; 12],
    ] {
        assert_ambiguous(
            &[dir("pkg/"), sized(entry(), size)],
            "pkg/a.js",
            Ambiguity::Number,
        );
    }
    // The checksum field, with the right sum in another spelling.
    let sum: u32 = entry()[..148]
        .iter()
        .chain(&entry()[156..512])
        .map(|byte| u32::from(*byte))
        .sum::<u32>()
        + 256;
    for spelled in [
        format!("{sum:08o}"),
        format!("\t{sum:06o}\0"),
        format!("+{sum:06o}\0"),
    ] {
        let mut entry = entry();
        entry[148..156].copy_from_slice(spelled.as_bytes());
        assert_ambiguous(&[dir("pkg/"), entry], "pkg/a.js", Ambiguity::Number);
    }
}

#[test]
fn wrong_header_checksum_is_refused() {
    let mut entry = file("pkg/a", b"");
    entry[300] ^= 1;
    assert_eq!(
        open(&[dir("pkg/"), entry]).err(),
        Some(ArchiveError::Unreadable(
            "member \"pkg/a\" has a wrong header checksum".to_owned()
        ))
    );
}

#[test]
fn header_that_starts_with_a_nul_is_refused() {
    let nameless = || with(file("pkg/a.js", b"x"), 0, b"\0");
    let why = Ambiguity::LeadingNul;
    for extension in [pax(b'x', &[("path", "pkg/a.js")]), long_name(b"pkg/a.js")] {
        assert_ambiguous(
            &[
                dir("pkg/"),
                extension,
                nameless(),
                file("pkg/a/index.js", b""),
            ],
            "pkg/a.js",
            why,
        );
    }
    // The extension header itself.
    let extension = with(pax(b'x', &[("path", "pkg/a.js")]), 0, b"\0");
    assert_ambiguous(&describing(&[extension], b""), "member at byte 512", why);
    assert_ambiguous(&[dir("pkg/"), nameless()], "member at byte 512", why);
}

#[test]
fn gnu_long_name_with_bytes_after_its_nul_is_refused() {
    for data in [&b"pkg/a.js\0x\nq"[..], b"pkg/a.js\0x", b"", b"\0"] {
        let extension = member("././@LongLink", b'L', data);
        assert_ambiguous(
            &describing(&[extension], b""),
            "pkg/short",
            Ambiguity::LongName,
        );
    }
}

#[test]
fn gnu_long_name_with_more_than_one_nul_is_refused() {
    for data in [&b"pkg/a.js\0\0"[..], b"pkg/a.js\0\0\0"] {
        let extension = member("././@LongLink", b'L', data);
        assert_ambiguous(
            &describing(&[extension], b""),
            "pkg/short",
            Ambiguity::LongName,
        );
    }
}

#[test]
fn top_level_proto_file_is_refused() {
    let why = Ambiguity::Proto;
    assert_ambiguous(
        &[dir("pkg/"), file("pkg/__proto__", b"")],
        "pkg/__proto__",
        why,
    );
    let extension = pax(b'x', &[("path", "pkg/__proto__")]);
    assert_ambiguous(&describing(&[extension], b""), "pkg/__proto__", why);
    for members in [
        [dir("pkg/"), file("pkg/x/__proto__", b"")],
        [dir("pkg/__proto__/"), file("pkg/__proto__/x", b"")],
    ] {
        assert!(open(&members).is_ok());
    }
}

#[test]
fn extension_header_without_a_known_magic_is_refused() {
    for other in [V7, b"ustar\0\0\0", b"tar     "] {
        for extension in [
            pax(b'x', &[("path", "pkg/notes.txt")]),
            with(long_name(b"pkg/notes.txt"), 0, b"pax\0"),
        ] {
            let members = [
                dir("pkg/"),
                magic(extension, other),
                file("pkg/build.rs", b"fn main() {}\n"),
            ];
            assert_ambiguous(&members, "pax", Ambiguity::ExtensionMagic);
        }
        let global = magic(pax(b'g', &[("comment", "c")]), other);
        assert_ambiguous(&[global, dir("pkg/")], "pax", Ambiguity::ExtensionMagic);
    }
}

#[test]
fn cargo_ok_is_refused_in_a_crate_only() {
    for (entry, name) in [
        (file("pkg/.cargo-ok", b"x"), "pkg/.cargo-ok"),
        (file("pkg/.Cargo-OK", b"x"), "pkg/.Cargo-OK"),
        (file("pkg/.cargo-ok/x", b"x"), "pkg/.cargo-ok/x"),
        (file("pkg/d/.cargo-ok", b"x"), "pkg/d/.cargo-ok"),
        (file("pkg/d/.cargo-ok/x", b"x"), "pkg/d/.cargo-ok/x"),
        (dir("pkg/d/.cargo-ok/"), "pkg/d/.cargo-ok"),
        // The Kelvin sign folds to `k`.
        (file("pkg/.cargo-o\u{212a}", b"x"), "pkg/.cargo-o\u{212a}"),
    ] {
        let members = [dir("pkg/"), entry];
        assert_refused(&tarball(&members), Some("pkg"), name, Ambiguity::CargoOk);
        assert!(open(&members).is_ok(), "{name}");
    }
    assert!(open_crate(&[dir("pkg/"), file("pkg/.cargo-ok.txt", b"")]).is_ok());
}

#[test]
fn pax_global_header_is_refused_in_a_crate_only() {
    let members = [
        pax(b'g', &[("comment", "0123456789abcdef")]),
        dir("pkg/"),
        file("pkg/a", b""),
    ];
    assert_refused(
        &tarball(&members),
        Some("pkg"),
        "pax",
        Ambiguity::GlobalInCrate,
    );
    assert!(open(&members).is_ok());
}

#[test]
fn unusable_directory_mode_is_refused_in_a_crate_only() {
    for (mode, why) in [
        (b"0000000\0", Ambiguity::DirectoryMode),
        (b"0000555\0", Ambiguity::DirectoryMode),
        (b"0000600\0", Ambiguity::DirectoryMode),
        (b"zzzzzzz\0", Ambiguity::Number),
        (b"00000755", Ambiguity::Number),
    ] {
        for (members, name) in [
            (
                [
                    dir("pkg/"),
                    with(dir("pkg/d/"), 100, mode),
                    file("pkg/d/a", b""),
                ],
                "pkg/d",
            ),
            (
                [
                    with(dir("pkg/"), 100, mode),
                    dir("pkg/d/"),
                    file("pkg/a", b""),
                ],
                "pkg",
            ),
        ] {
            assert_refused(&tarball(&members), Some("pkg"), name, why);
            assert!(open(&members).is_ok());
        }
    }
    // Owner `rwx` is enough, and a file's mode does not matter.
    let members = [
        with(dir("pkg/"), 100, b"0000700\0"),
        with(file("pkg/a", b""), 100, b"0000000\0"),
        with(file("pkg/b", b""), 100, b"zzzzzzz\0"),
    ];
    assert!(open_crate(&members).is_ok());
}

#[test]
fn bounds_are_exact() {
    let path = |name: &str| describing(&[pax(b'x', &[("path", name)])], b"");
    // A component of 255 bytes, of a file or a directory.
    for suffix in ["", "/x"] {
        let at = format!("pkg/{}{suffix}", "c".repeat(255));
        assert!(open(&path(&at)).is_ok());
        assert!(open_crate(&path(&at)).is_ok());
        let over = format!("pkg/{}{suffix}", "c".repeat(256));
        assert_ambiguous(&path(&over), &over, Ambiguity::ComponentTooLong);
    }
    // A name of 512 bytes, its top directory included.
    let at = format!("pkg/{}{}", "dir/".repeat(126), "abcd");
    assert_eq!(at.len(), 512);
    assert!(open(&path(&at)).is_ok());
    assert!(open_crate(&path(&at)).is_ok());
    let over = format!("{at}e");
    assert_ambiguous(&path(&over), &over, Ambiguity::NameTooLong);
    // An extension header of one mebibyte.
    let filled = |length: usize| {
        let value = "v".repeat(length - "1048576 comment=\n".len());
        let extension = pax(b'x', &[("comment", &value)]);
        assert_eq!(extension.len(), 512 + length.next_multiple_of(512));
        describing(&[extension], b"")
    };
    assert!(open(&filled(1024 * 1024)).is_ok());
    assert!(open_crate(&filled(1024 * 1024)).is_ok());
    assert_ambiguous(&filled(1024 * 1024 + 1), "pax", Ambiguity::ExtensionTooLong);
}

#[test]
fn directory_spelled_in_two_ways_is_refused() {
    let src = |path: &str| file(&format!("pkg/{path}"), b"");
    for (members, name) in [
        (vec![src("Src/a.js"), src("src/b.js")], "pkg/src/b.js"),
        (vec![src("src/b.js"), src("Src/a.js")], "pkg/Src/a.js"),
        (vec![src("\u{e9}/a"), src("e\u{301}/b")], "pkg/e\u{301}/b"),
        (vec![src("\u{df}/a"), src("ss/b")], "pkg/ss/b"),
        (vec![dir("pkg/Src/"), src("src/b.js")], "pkg/src/b.js"),
        (vec![src("src/b.js"), dir("pkg/Src/")], "pkg/Src"),
        // This order pins the key order: `src.txt` sorts before `src/`.
        (
            vec![dir("pkg/Src/"), src("src.txt"), src("src/b.js")],
            "pkg/src/b.js",
        ),
        (
            vec![src("a/Deep/x"), src("a/b"), src("a/deep/y")],
            "pkg/a/deep/y",
        ),
    ] {
        assert_ambiguous(&members, name, Ambiguity::DirectorySpelling);
    }
    // The same directory twice, in two spellings.
    for (first, second) in [("Src", "src"), ("\u{e9}", "e\u{301}")] {
        let members = [
            dir(&format!("pkg/{first}/")),
            dir(&format!("pkg/{second}/")),
        ];
        for result in [open(&members), open_crate(&members)] {
            assert_eq!(
                result.err(),
                Some(ArchiveError::Collision {
                    name: format!("pkg/{second}"),
                    other: first.to_owned(),
                })
            );
        }
    }
}

#[test]
fn match_before_the_start_of_the_output_is_not_gzip() {
    // A deflate match that points before the first byte, with a checksum that fits zeros there.
    let stream = [
        0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03, 0xab, 0x00, 0x5e, 0x00, 0x00,
        0x00, 0x6f, 0x57, 0xcf, 0x8f, 0x04, 0x00, 0x00, 0x00,
    ];
    assert!(matches!(
        unpack(&stream, 1024).1,
        Err(ArchiveError::NotGzip(_))
    ));
}

#[test]
fn archive_without_an_end_block_is_refused() {
    let members = [dir("pkg/"), file("pkg/a", b"x")].concat();
    for rest in [0, 1, 511] {
        let tar = [members.clone(), vec![0; rest]].concat();
        for top in [None, Some("pkg")] {
            assert_refused(&tar, top, "member at byte 1536", Ambiguity::NoEnd);
        }
    }
    // One zero block is enough.
    let tar = [members, vec![0; 512]].concat();
    assert!(open_gz(&gz(&tar), None, &Limits::default()).is_ok());
}

#[test]
fn gnu_long_link_is_refused() {
    let link = member("././@LongLink", b'K', b"target\0");
    assert_ambiguous(
        &describing(&[link], b""),
        "././@LongLink",
        Ambiguity::LongLink,
    );
}

#[test]
fn nul_in_a_pax_path_is_refused() {
    assert_ambiguous(
        &describing(&[pax(b'x', &[("path", "pkg/a\0b")])], b""),
        "pkg/a\0b",
        Ambiguity::NulInName,
    );
}

#[test]
fn blank_name_is_refused_under_the_name_the_header_gives() {
    let path = |value| pax(b'x', &[("path", value)]);
    for (extension, entry, name, why) in [
        (path(""), file("pkg/a", b""), "pkg/a", Unsafety::Component),
        (path(""), dir("pkg/d"), "pkg/d", Unsafety::Component),
        (path("/"), dir("pkg/d"), "pkg/d", Unsafety::Component),
        (long_name(b"/"), dir("pkg/d"), "pkg/d", Unsafety::Component),
        (path("//"), dir("pkg/d"), "pkg/d", Unsafety::Absolute),
    ] {
        let members = [dir("pkg/"), extension, entry];
        for result in [open(&members), open_crate(&members)] {
            assert_eq!(
                result.err(),
                Some(ArchiveError::Unsafe {
                    name: name.to_owned(),
                    why,
                })
            );
        }
    }
    assert_ambiguous(
        &[dir("pkg/"), path("/"), file("pkg/a", b"")],
        "pkg/a",
        Ambiguity::FileSlash,
    );
}

#[test]
fn lookup_with_a_nul_finds_nothing() {
    let archive = open(&[file("pkg/a/b", b"")]).unwrap();
    assert_eq!(archive.has("a\0b"), Ok(false));
}

#[test]
fn member_past_the_end_is_refused() {
    let entry = sized(file("pkg/a", b"x"), b"00000010000\0");
    assert_eq!(
        open(&[dir("pkg/"), entry]).err(),
        Some(ArchiveError::Unreadable(
            "member \"pkg/a\" lies past the end".to_owned()
        ))
    );
    // The largest size the field can give.
    let entry = sized(file("pkg/a", b"x"), b"77777777777\0");
    assert!(matches!(
        open(&[dir("pkg/"), entry]),
        Err(ArchiveError::Unreadable(_))
    ));
}

#[test]
fn a_long_name_is_cut_in_errors() {
    let long = "\u{e9}".repeat(201);
    let shown = format!("{}…", "\u{e9}".repeat(200));
    let name = || long.clone();
    for error in [
        ArchiveError::NotUtf8 { name: name() },
        ArchiveError::Ambiguous {
            name: name(),
            why: Ambiguity::FileSlash,
        },
        ArchiveError::GlobalHeader {
            name: name(),
            key: "size".to_owned(),
        },
        ArchiveError::Unsafe {
            name: name(),
            why: Unsafety::Link,
        },
        ArchiveError::OutsideTop {
            name: name(),
            top: name(),
        },
        ArchiveError::Collision {
            name: name(),
            other: name(),
        },
        ArchiveError::CaseOnly {
            other: name(),
            path: name(),
        },
        ArchiveError::NoFile(name()),
        ArchiveError::OverMemberCap {
            path: name(),
            cap: 1,
        },
    ] {
        let text = error.to_string();
        assert!(text.contains(&shown), "{text}");
        assert!(!text.contains(&long), "{text}");
    }
    let whole = "\u{e9}".repeat(200);
    let text = ArchiveError::NoFile(whole.clone()).to_string();
    assert_eq!(text, format!("archive has no file {whole:?}"));

    // The texts the walk writes itself.
    let long = format!("pkg/{}", "n".repeat(250));
    let shown = format!("pkg/{}…", "n".repeat(196));
    let mut corrupt = file("pkg/a", b"");
    corrupt[300] ^= 1;
    for last in [
        corrupt,
        member("pkg/d", b'5', b"hidden"),
        sized(file("pkg/a", b""), b"00000010000\0"),
    ] {
        let extension = long_name(long.as_bytes());
        match open(&[dir("pkg/"), extension, last]) {
            Err(error @ ArchiveError::Unreadable(_)) => {
                let text = error.to_string();
                assert!(text.contains(&shown), "{text}");
            }
            other => panic!("expected an unreadable archive, got {other:?}"),
        }
    }
}

/// An archive the reader accepts: what states its paths and sizes, its members after the
/// manifests, and the files an installer unpacks from them.
struct Accepted {
    label: &'static str,
    members: Vec<Vec<u8>>,
    files: Vec<(String, &'static [u8])>,
}

/// One archive for each accepted way to state a path and a size, one laid out as each packer
/// writes it, and one for each accepted way to spell a path with `.` components or to repeat a
/// file with the same bytes. Their top directory is `accepted-1.0.0`.
fn accepted() -> Vec<Accepted> {
    const TOP: &str = "accepted-1.0.0";
    let in_top = |path: &str| format!("{TOP}/{path}");
    let deep = format!("lib/{}/{}.js", "d".repeat(80), "f".repeat(60));
    let case = |label, members, files: &[(&str, &'static [u8])]| Accepted {
        label,
        members,
        files: files
            .iter()
            .map(|(path, data)| ((*path).to_owned(), *data))
            .collect(),
    };
    let named = |name: &str, data: &[u8]| file(&in_top(name), data);
    let short = |data: &[u8]| file(&in_top("placeholder/"), data);
    let prefixed = |prefix: &str, name: &str, data: &[u8]| {
        let size = data.len() as u64;
        [
            header(name.as_bytes(), prefix.as_bytes(), b'0', size, b""),
            padded(data),
        ]
        .concat()
    };
    // A block that a reader which lost its place would take for a header.
    const BLOCK: &[u8] = &[b'x'; 512];
    vec![
        case(
            "name fields under each magic",
            vec![
                named("ustar.js", b"one"),
                magic(named("gnu.js", b"two"), GNU),
                magic(named("none.js", b"three"), V7),
                magic(member(&in_top("nul.js"), 0, b"four"), V7),
                named("a\nb c.js", b"five"),
            ],
            &[
                ("ustar.js", b"one"),
                ("gnu.js", b"two"),
                ("none.js", b"three"),
                ("nul.js", b"four"),
                ("a\nb c.js", b"five"),
            ],
        ),
        case(
            "ustar prefix",
            vec![
                [
                    header(b"lib.js", in_top("src").as_bytes(), b'0', 1, b""),
                    padded(b"1"),
                ]
                .concat(),
                [
                    header(b"top.js", TOP.as_bytes(), b'0', 1, b""),
                    padded(b"2"),
                ]
                .concat(),
            ],
            &[("src/lib.js", b"1"), ("top.js", b"2")],
        ),
        case(
            "pax path",
            vec![
                pax(b'x', &[("path", &in_top(&deep))]),
                short(b"deep"),
                pax(b'x', &[("mtime", "1.5"), ("path", &in_top("\u{e9}.js"))]),
                short(b"accent"),
                pax(b'x', &[("mtime", "1.5")]),
                named("plain.js", b"plain"),
            ],
            &[
                (&deep, b"deep"),
                ("\u{e9}.js", b"accent"),
                ("plain.js", b"plain"),
            ],
        ),
        case(
            "GNU long name with and without its NUL",
            vec![
                magic(long_name(in_top(&deep).as_bytes()), GNU),
                magic(short(b"deep"), GNU),
                magic(
                    member("././@LongLink", b'L', in_top("bare.js").as_bytes()),
                    GNU,
                ),
                magic(short(b"bare"), GNU),
            ],
            &[(&deep, b"deep"), ("bare.js", b"bare")],
        ),
        case(
            "directories by each name",
            vec![
                dir(&in_top("")),
                dir(&in_top("plain")),
                named("plain/a.js", b"1"),
                pax(b'x', &[("path", &in_top("pax/"))]),
                dir(&in_top("short")),
                named("pax/a.js", b"2"),
                long_name(in_top("gnu/").as_bytes()),
                dir(&in_top("short")),
                named("gnu/a.js", b"3"),
            ],
            &[("plain/a.js", b"1"), ("pax/a.js", b"2"), ("gnu/a.js", b"3")],
        ),
        case(
            "size field spellings",
            vec![
                sized(named("zeros.js", BLOCK), b"00000001000\0"),
                sized(named("space.js", BLOCK), b"00000001000 "),
                sized(named("both.js", BLOCK), b"0000001000 \0"),
                sized(named("lead.js", BLOCK), b"      1000 \0"),
                sized(named("nuls.js", BLOCK), b"1000\0\0\0\0\0\0\0\0"),
                sized(named("spaces.js", BLOCK), b"1000        "),
                named("empty.js", b""),
                named("one.js", b"1"),
            ],
            &[
                ("zeros.js", BLOCK),
                ("space.js", BLOCK),
                ("both.js", BLOCK),
                ("lead.js", BLOCK),
                ("nuls.js", BLOCK),
                ("spaces.js", BLOCK),
                ("empty.js", b""),
                ("one.js", b"1"),
            ],
        ),
        case(
            "as npm pack writes",
            vec![
                [
                    with(
                        pax(
                            b'x',
                            &[
                                ("path", &in_top(&deep)),
                                ("mtime", "499162500"),
                                ("size", "512"),
                            ],
                        ),
                        0,
                        b"PaxHeader/f.js",
                    ),
                    named("f.js", BLOCK),
                ]
                .concat(),
                named("index.js", b"module.exports = 1;\n"),
            ],
            &[(&deep, BLOCK), ("index.js", b"module.exports = 1;\n")],
        ),
        case(
            "as the macOS tar writes",
            vec![
                dir(&in_top("")),
                member(
                    "PaxHeader/b.txt",
                    b'x',
                    &[
                        record("mtime", b"1765843200.123456789"),
                        record("LIBARCHIVE.xattr.com.apple.provenance", b"AQIAkEMKiuU2dHc"),
                        record(
                            "SCHILY.xattr.com.apple.provenance",
                            b"\x01\x02\x00\x90\x43\x0a\x8a\xe5\x36\x74\x77",
                        ),
                        record("path", in_top("b.txt").as_bytes()),
                    ]
                    .concat(),
                ),
                named("a.txt", b"hello"),
            ],
            &[("b.txt", b"hello")],
        ),
        case(
            "dots in name fields",
            vec![
                named("./a.js", b"a"),
                named("././d/./x.js", b"x"),
                named("d/./y.js", b"y"),
            ],
            &[("a.js", b"a"), ("d/x.js", b"x"), ("d/y.js", b"y")],
        ),
        case(
            "dots under other magics",
            vec![
                magic(named("./a.js", b"a"), GNU),
                magic(named("./b.js", b"b"), V7),
                magic(member(&in_top("d/./c.js"), 0, b"c"), V7),
            ],
            &[("a.js", b"a"), ("b.js", b"b"), ("d/c.js", b"c")],
        ),
        case(
            "dots around a ustar prefix",
            vec![
                prefixed(&in_top("."), "p.js", b"p"),
                prefixed(&in_top("./src"), "q.js", b"q"),
                prefixed(TOP, "./r.js", b"r"),
                prefixed(&in_top("s"), "./t.js", b"t"),
                prefixed(&in_top("s/."), "././u.js", b"u"),
            ],
            &[
                ("p.js", b"p"),
                ("src/q.js", b"q"),
                ("r.js", b"r"),
                ("s/t.js", b"t"),
                ("s/u.js", b"u"),
            ],
        ),
        case(
            "dots in pax paths",
            vec![
                pax(b'x', &[("path", &in_top("./a.js"))]),
                short(b"a"),
                pax(b'x', &[("path", &in_top("d/././b.js"))]),
                short(b"b"),
            ],
            &[("a.js", b"a"), ("d/b.js", b"b")],
        ),
        case(
            "dots in GNU long names",
            vec![
                magic(long_name(in_top("./a.js").as_bytes()), GNU),
                magic(short(b"a"), GNU),
                magic(
                    member("././@LongLink", b'L', in_top("d/./b.js").as_bytes()),
                    GNU,
                ),
                magic(short(b"b"), GNU),
            ],
            &[("a.js", b"a"), ("d/b.js", b"b")],
        ),
        case(
            "dots in directories",
            vec![
                dir(&in_top("./")),
                dir(&in_top("./e/")),
                named("e/1.js", b"1"),
                dir(&in_top("f/./")),
                named("f/2.js", b"2"),
                dir(&in_top("g/.")),
                named("g/3.js", b"3"),
                pax(b'x', &[("path", &in_top("./h/"))]),
                dir(&in_top("short")),
                named("h/4.js", b"4"),
            ],
            &[
                ("e/1.js", b"1"),
                ("f/2.js", b"2"),
                ("g/3.js", b"3"),
                ("h/4.js", b"4"),
            ],
        ),
        case(
            "a repeated file",
            vec![
                named("./dist/index.js", b"module.exports = 1;\n"),
                named("dist/index.js", b"module.exports = 1;\n"),
            ],
            &[("dist/index.js", b"module.exports = 1;\n")],
        ),
        case(
            "a file repeated from each name source",
            vec![
                named("a.js", b"same"),
                pax(b'x', &[("path", &in_top("a.js"))]),
                short(b"same"),
                magic(long_name(in_top("a.js").as_bytes()), GNU),
                magic(short(b"same"), GNU),
                prefixed(TOP, "a.js", b"same"),
            ],
            &[("a.js", b"same")],
        ),
        case(
            "an empty repeated file",
            vec![named("a.js", b""), named("./a.js", b"")],
            &[("a.js", b"")],
        ),
    ]
}

/// The archive of `case`, with the manifests both installers need before its members.
fn accepted_tar(case: &Accepted) -> Vec<u8> {
    let mut members = vec![
        file("accepted-1.0.0/Cargo.toml", ACCEPTED_TOML),
        file("accepted-1.0.0/package.json", ACCEPTED_JSON),
    ];
    members.extend(case.members.iter().cloned());
    tarball(&members)
}

const ACCEPTED_TOML: &[u8] =
    b"[package]\nname = \"accepted\"\nversion = \"1.0.0\"\n[lib]\npath = \"Cargo.toml\"\n";
const ACCEPTED_JSON: &[u8] = b"{\"name\":\"accepted\",\"version\":\"1.0.0\"}";

/// The files each case lists are what pnpm 10.12.1 and Cargo 1.99 and 1.87 unpacked from the same
/// archive. A repeated file is served once, with the bytes every copy has.
#[test]
fn accepted_forms_match_the_installers() {
    for case in accepted() {
        let gzipped = gz(&accepted_tar(&case));
        for top in [None, Some("accepted-1.0.0")] {
            let mut archive = open_gz(&gzipped, top, &Limits::default())
                .unwrap_or_else(|error| panic!("{}: {error}", case.label));
            let paths: Vec<String> = archive.index.files.keys().cloned().collect();
            archive.load(&paths).unwrap();
            let mut expected = vec![
                ("Cargo.toml".to_owned(), ACCEPTED_TOML),
                ("package.json".to_owned(), ACCEPTED_JSON),
            ];
            expected.extend(case.files.iter().cloned());
            expected.sort();
            let served: Vec<(String, &[u8])> = archive
                .index
                .files
                .keys()
                .map(|path| (path.clone(), archive.read(path).unwrap()))
                .collect();
            assert_eq!(served, expected, "{}", case.label);
        }
    }
}

// --- the stream ------------------------------------------------------------------------------

/// `length` bytes that gzip cannot shrink.
fn noise(length: usize) -> Vec<u8> {
    let mut state = 0x2545_f491_4f6c_dd1d_u64;
    (0..length)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state.to_le_bytes()[0]
        })
        .collect()
}

/// The members `pkg/` and `pkg/../evil`, which breaks a member rule.
fn unsafe_members() -> Vec<Vec<u8>> {
    vec![dir("pkg/"), file("pkg/../evil", b"x")]
}

/// `gzipped` with the byte at `from_end` bytes before its end flipped.
fn flipped(mut gzipped: Vec<u8>, from_end: usize) -> Vec<u8> {
    let at = gzipped.len() - from_end;
    gzipped[at] ^= 0xff;
    gzipped
}

#[test]
fn a_stream_failure_wins_over_a_member_rule() {
    let limits = Limits {
        total: 100_000,
        ..Limits::default()
    };
    let tar = tarball(&unsafe_members());
    assert!(matches!(
        open_gz(&gz(&tar), None, &limits),
        Err(ArchiveError::Unsafe { .. })
    ));
    let gzipped = gz(&tar);
    let truncated = gzipped[..gzipped.len() - 4].to_vec();
    let corrupt = flipped(gzipped.clone(), 8);
    let oversized = gz(&[tar.clone(), vec![0; 100_000]].concat());
    let mut trailed = gzipped;
    trailed.push(b'x');
    for (gzipped, expected) in [
        (truncated, ArchiveError::Truncated),
        (oversized, ArchiveError::OverTotal(100_000)),
        (trailed, ArchiveError::DataAfterGzip),
    ] {
        assert_eq!(open_gz(&gzipped, None, &limits).err(), Some(expected));
    }
    assert!(matches!(
        open_gz(&corrupt, None, &limits),
        Err(ArchiveError::NotGzip(_))
    ));
}

#[test]
fn the_first_member_rule_wins() {
    let members = [
        dir("pkg/"),
        file("pkg/../evil", b"x"),
        file("/absolute", b"x"),
        file("other/a", b"x"),
    ];
    assert_eq!(
        open(&members).err(),
        Some(ArchiveError::Unsafe {
            name: "pkg/../evil".to_owned(),
            why: Unsafety::Component,
        })
    );
}

#[test]
fn data_far_after_the_tar_end_is_refused() {
    let mut tar = tarball(&crate_members());
    tar.extend(vec![0u8; 200_000]);
    assert!(open_gz(&gz(&tar), None, &Limits::default()).is_ok());
    tar.push(b'x');
    assert_eq!(
        open_gz(&gz(&tar), None, &Limits::default()).err(),
        Some(ArchiveError::DataAfterEnd)
    );
}

#[test]
fn a_bomb_after_the_tar_end_is_refused() {
    let limits = Limits {
        total: 200_000,
        ..Limits::default()
    };
    let tar = tarball(&crate_members());
    let at_bound = [tar.clone(), vec![0; 200_000 - tar.len()]].concat();
    assert!(open_gz(&gz(&at_bound), None, &limits).is_ok());
    let over = [tar.clone(), vec![0; 200_001 - tar.len()]].concat();
    assert_eq!(
        open_gz(&gz(&over), None, &limits).err(),
        Some(ArchiveError::OverTotal(200_000))
    );
}

#[test]
fn a_damaged_gzip_trailer_after_the_tar_end_is_refused() {
    let gzipped = gz(&tarball(&crate_members()));
    // The CRC-32 of the data, then its length.
    for from_end in [8, 1] {
        assert!(
            matches!(
                open_gz(
                    &flipped(gzipped.clone(), from_end),
                    None,
                    &Limits::default()
                ),
                Err(ArchiveError::NotGzip(_))
            ),
            "{from_end}"
        );
    }
}

#[test]
fn a_stream_that_ends_in_the_padding_has_no_end() {
    let start = [dir("pkg/"), header(b"pkg/a", b"", b'0', 1, b"")].concat();
    for padding in [0, 100, 510] {
        let tar = [start.clone(), b"x".to_vec(), vec![0; padding]].concat();
        for top in [None, Some("pkg")] {
            assert_refused(&tar, top, "member at byte 1536", Ambiguity::NoEnd);
        }
    }
}

#[test]
fn a_file_that_was_not_loaded_is_not_served() {
    let mut archive = open_gz(
        &gz(&tarball(&crate_members())),
        Some("pkg-1.0.0"),
        &Limits::default(),
    )
    .unwrap();
    // The walk keeps the manifest.
    assert_eq!(
        archive.read("Cargo.toml").unwrap(),
        b"[package]\nname = \"pkg\"\n"
    );
    assert_eq!(
        archive.read("build.rs"),
        Err(ArchiveError::NotLoaded("build.rs".to_owned()))
    );
    assert_eq!(
        archive.load(&["build.rs".to_owned(), "missing".to_owned()]),
        Err(ArchiveError::NoFile("missing".to_owned()))
    );
    assert_eq!(
        archive.read("build.rs"),
        Err(ArchiveError::NotLoaded("build.rs".to_owned()))
    );
    archive
        .load(&["build.rs".to_owned(), "Cargo.toml".to_owned()])
        .unwrap();
    assert_eq!(archive.read("build.rs").unwrap(), b"fn main() {}\n");
    assert_eq!(
        archive.read("README.md"),
        Err(ArchiveError::NotLoaded("README.md".to_owned()))
    );
    // A manifest over the member bound is not kept.
    let limits = Limits {
        member: 10,
        ..Limits::default()
    };
    let archive = open_gz(&gz(&tarball(&crate_members())), None, &limits).unwrap();
    assert!(matches!(
        archive.read("Cargo.toml"),
        Err(ArchiveError::OverMemberCap { .. })
    ));
}

/// A packed archive held in memory whose reads fail after `after` bytes once it has been read
/// from its start `failing` times.
struct FailingSource {
    data: Cursor<Vec<u8>>,
    starts: usize,
    failing: usize,
    after: u64,
}

impl Read for FailingSource {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.starts < self.failing {
            return self.data.read(out);
        }
        let left = self.after.saturating_sub(self.data.position());
        if left == 0 {
            return Err(io::Error::from_raw_os_error(5));
        }
        let wanted = out.len().min(usize::try_from(left).unwrap_or(usize::MAX));
        self.data.read(&mut out[..wanted])
    }
}

impl Seek for FailingSource {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        if to == SeekFrom::Start(0) {
            self.starts += 1;
        }
        self.data.seek(to)
    }
}

#[test]
fn a_failed_second_pass_keeps_nothing() {
    let gzipped = gz(&tarball(&[
        dir("pkg/"),
        file("pkg/a", b"early"),
        file("pkg/noise", &noise(400_000)),
        file("pkg/b", b"late"),
    ]));
    // `open` reads from the start twice, for the digest and for the walk; `load` a third time.
    let source = FailingSource {
        data: Cursor::new(gzipped.clone()),
        starts: 0,
        failing: 3,
        after: gzipped.len() as u64 / 2,
    };
    let mut archive = Archive::open(
        source,
        &Expected::Checksum(&sha256(&gzipped)),
        None,
        &Limits::default(),
    )
    .unwrap();
    let result = archive.load(&["b".to_owned(), "a".to_owned()]);
    assert!(matches!(result, Err(ArchiveError::Packed(_))), "{result:?}");
    for path in ["a", "b"] {
        assert_eq!(
            archive.read(path),
            Err(ArchiveError::NotLoaded(path.to_owned()))
        );
    }
}

#[test]
fn a_packed_archive_that_cannot_be_read_is_refused() {
    let gzipped = gz(&tarball(&crate_members()));
    let source = FailingSource {
        data: Cursor::new(gzipped.clone()),
        starts: 0,
        failing: 1,
        after: 10,
    };
    let result = Archive::open(
        source,
        &Expected::Checksum(&sha256(&gzipped)),
        None,
        &Limits::default(),
    );
    assert!(matches!(result, Err(ArchiveError::Packed(_))), "{result:?}");
}

#[test]
fn a_source_that_fails_during_the_walk_is_refused() {
    let gzipped = gz(&tarball(&[
        dir("pkg/"),
        file("pkg/a", b"early"),
        file("pkg/noise", &noise(400_000)),
    ]));
    // `open` reads from the start once for the digest; the second read fails halfway.
    let source = FailingSource {
        data: Cursor::new(gzipped.clone()),
        starts: 0,
        failing: 2,
        after: gzipped.len() as u64 / 2,
    };
    let result = Archive::open(
        source,
        &Expected::Checksum(&sha256(&gzipped)),
        None,
        &Limits::default(),
    );
    assert!(matches!(result, Err(ArchiveError::Packed(_))), "{result:?}");
}

/// A packed archive held in memory that gives `first` until it has been read from its start
/// `changing` times, and `then` after.
struct ChangingSource {
    first: Cursor<Vec<u8>>,
    then: Cursor<Vec<u8>>,
    starts: usize,
    changing: usize,
}

impl ChangingSource {
    fn new(first: &[u8], then: &[u8], changing: usize) -> Self {
        Self {
            first: Cursor::new(first.to_vec()),
            then: Cursor::new(then.to_vec()),
            starts: 0,
            changing,
        }
    }

    fn current(&mut self) -> &mut Cursor<Vec<u8>> {
        if self.starts < self.changing {
            &mut self.first
        } else {
            &mut self.then
        }
    }
}

impl Read for ChangingSource {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        self.current().read(out)
    }
}

impl Seek for ChangingSource {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        if to == SeekFrom::Start(0) {
            self.starts += 1;
        }
        self.current().seek(to)
    }
}

#[test]
fn a_source_that_changes_after_the_digest_is_refused() {
    let checked = gz(&tarball(&crate_members()));
    // An archive the walk would accept, of a different digest.
    let swapped = gz(&tarball(&[dir("pkg/"), file("pkg/a", b"other")]));
    let checksum = sha256(&checked);
    let integrity = sha512(&checked);
    for (expected, mismatch) in [
        (
            Expected::Checksum(&checksum),
            ArchiveError::ChecksumMismatch,
        ),
        (
            Expected::Integrity(&integrity),
            ArchiveError::IntegrityMismatch,
        ),
    ] {
        let source = ChangingSource::new(&checked, &swapped, 2);
        let result = Archive::open(source, &expected, None, &Limits::default());
        assert_eq!(result.err(), Some(mismatch));
    }
}

#[test]
fn a_source_that_changes_before_the_load_keeps_nothing() {
    let members = |build: &[u8]| {
        vec![
            dir("pkg-1.0.0/"),
            file("pkg-1.0.0/Cargo.toml", b"[package]\nname = \"pkg\"\n"),
            file("pkg-1.0.0/build.rs", build),
        ]
    };
    // The same layout, with other bytes in the file the load reads.
    let checked = gz(&tarball(&members(b"fn main() {}\n")));
    let swapped = gz(&tarball(&members(b"fn evil() {}\n")));
    let source = ChangingSource::new(&checked, &swapped, 3);
    let mut archive = Archive::open(
        source,
        &Expected::Checksum(&sha256(&checked)),
        None,
        &Limits::default(),
    )
    .unwrap();
    assert_eq!(
        archive.load(&["build.rs".to_owned()]),
        Err(ArchiveError::ChecksumMismatch)
    );
    assert_eq!(
        archive.read("build.rs"),
        Err(ArchiveError::NotLoaded("build.rs".to_owned()))
    );
}
