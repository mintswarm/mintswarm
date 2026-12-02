//! The archive reader on archives built here: a raw tar header writer gives ustar headers with
//! any name, type, size and link, pax `x` and `g` records and GNU long-name `L` records, and
//! `flate2` gzips them. Refusals are checked by their `ArchiveError` variant.

use std::io::Write as _;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use flate2::Compression;
use flate2::write::GzEncoder;
use sha2::{Digest as _, Sha256, Sha512};

use super::{Archive, ArchiveError, Expected, Limits, Unsafety, check_digest};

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
    block[148..156].copy_from_slice(b"        ");
    let sum: u32 = block.iter().map(|byte| u32::from(*byte)).sum();
    block[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    block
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
    member(name, b'5', b"")
}

/// A pax record set of type `kind` (`x` or `g`).
fn pax(kind: u8, records: &[(&str, &str)]) -> Vec<u8> {
    let mut body = Vec::new();
    for (key, value) in records {
        let rest = format!(" {key}={value}\n");
        let mut length = rest.len() + 1;
        while format!("{length}").len() + rest.len() != length {
            length += 1;
        }
        body.extend(format!("{length}{rest}").as_bytes());
    }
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
    Archive::open(gzipped, &Expected::Checksum(&sha256(gzipped)), top, limits)
}

/// Opens the members, with the tar end, under their own checksum and the default limits.
fn open(members: &[Vec<u8>]) -> Result<Archive, ArchiveError> {
    open_gz(&gz(&tarball(members)), None, &Limits::default())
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
    let archive = open_gz(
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
    let archive = Archive::open(
        &gzipped,
        &Expected::Integrity(&integrity),
        Some("package"),
        &Limits::default(),
    )
    .unwrap();
    assert!(archive.has("package.json").unwrap());
    assert_eq!(archive.read("index.js").unwrap(), b"module.exports = 1;\n");
    assert!(archive.rust_under("").unwrap().is_empty());
}

#[test]
fn default_limits_are_prefetch_bounds() {
    assert_eq!(
        Limits::default(),
        Limits {
            total: 128 * 1024 * 1024,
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

#[test]
fn dot_component() {
    assert_eq!(
        unsafety(open(&[dir("pkg/"), file("pkg/./a", b"")])),
        Unsafety::Component
    );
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
    let archive = open_gz(&gzipped, None, &limits).unwrap();
    assert_eq!(
        archive.read("big"),
        Err(ArchiveError::OverMemberCap {
            path: "big".to_owned(),
            cap: 1_000,
        })
    );
    assert_eq!(archive.read("small").unwrap().len(), 1_000);
}

#[test]
fn checksum_mismatch_refused_before_gunzip() {
    let result = Archive::open(
        b"not gzip at all",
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
        b"not gzip at all",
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
            &gzipped,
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
    assert_eq!(check_digest(data, &Expected::Checksum(&upper)), Ok(()));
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
            &gzipped,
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
        check_digest(b"bytes", &Expected::Integrity(integrity)),
        Err(ArchiveError::NoSha512)
    );
}

#[test]
fn git_archive_directory_entries_open() {
    let archive = open(&[
        dir("pkg/"),
        dir("pkg/src/"),
        file("pkg/src/lib.rs", b""),
        // The old V7 form: a NUL type whose name ends in `/` is a directory.
        member("pkg/d/", 0, b""),
        file("pkg/d/x.rs", b""),
    ])
    .unwrap();
    assert_eq!(archive.rust_under("").unwrap(), ["d/x.rs", "src/lib.rs"]);
    assert_eq!(archive.size("d"), None);
}

#[test]
fn ustar_prefix_is_joined() {
    let long = header(b"lib.rs", b"pkg/src", b'0', 0, b"");
    let archive = open(&[dir("pkg/"), long]).unwrap();
    assert!(archive.has("src/lib.rs").unwrap());
}

#[test]
fn nul_type_with_pax_path_slash_is_a_file() {
    let mut entry = pax(b'x', &[("path", "pkg/f/")]);
    entry.extend(member("pkg/f", 0, b"data"));
    let archive = open(&[dir("pkg/"), entry]).unwrap();
    assert_eq!(archive.read("f").unwrap(), b"data");
}

#[test]
fn repeated_directory_is_allowed() {
    assert!(open(&[dir("pkg/"), dir("pkg/src/"), dir("pkg/src/")]).is_ok());
}

#[test]
fn file_then_directory_of_same_path() {
    let archive = open(&[dir("pkg/"), file("pkg/a", b"x"), dir("pkg/a/")]).unwrap();
    assert_eq!(archive.read("a").unwrap(), b"x");
    let refused = open(&[dir("pkg/"), dir("pkg/a/"), file("pkg/a", b"x")]);
    assert!(matches!(refused, Err(ArchiveError::Collision { .. })));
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
fn pax_size_governs_the_member() {
    let mut entry = pax(b'x', &[("size", "5")]);
    entry.extend(header(b"pkg/a", b"", b'0', 0, b""));
    entry.extend(padded(b"hello"));
    let archive = open(&[dir("pkg/"), entry, file("pkg/b", b"b")]).unwrap();
    assert_eq!(archive.size("a"), Some(5));
    assert_eq!(archive.read("a").unwrap(), b"hello");
    assert_eq!(archive.read("b").unwrap(), b"b");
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

    let path = pax(b'g', &[("path", "pkg/evil")]);
    assert_eq!(
        open(&[path, dir("pkg/")]).err(),
        Some(ArchiveError::GlobalHeader("path".to_owned()))
    );
}

#[test]
fn non_utf8_name_is_refused() {
    let entry = header(b"pkg/\xff", b"", b'0', 0, b"");
    assert_eq!(
        open(&[dir("pkg/"), entry]).err(),
        Some(ArchiveError::NotUtf8)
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
fn gnu_long_name_beside_a_different_pax_path_is_refused() {
    let mut entry = pax(b'x', &[("path", "pkg/one")]);
    entry.extend(long_name(b"pkg/two"));
    entry.extend(file("pkg/short", b""));
    let result = open(&[dir("pkg/"), entry]);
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
    let result = open(&[entry, dir("pkg/"), file("pkg/a", b"")]);
    assert_eq!(
        result.err(),
        Some(ArchiveError::Unreadable(
            "a pax global header has extension headers".to_owned()
        ))
    );
}

#[test]
fn gnu_long_name_before_global_header_is_refused() {
    let mut entry = long_name(b"pkg/long");
    entry.extend(pax(b'g', &[("comment", "c")]));
    let result = open(&[entry, dir("pkg/"), file("pkg/a", b"")]);
    assert_eq!(
        result.err(),
        Some(ArchiveError::Unreadable(
            "a pax global header has extension headers".to_owned()
        ))
    );
}

#[test]
fn gunzip_capacity_stays_within_the_bound() {
    let total = 300_000;
    let at_bound = super::gunzip(&gz(&vec![0u8; 300_000]), total).unwrap();
    assert_eq!(at_bound.len(), 300_000);
    assert!(at_bound.capacity() as u64 <= total + 1);
}
