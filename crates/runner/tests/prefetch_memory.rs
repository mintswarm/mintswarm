//! The memory `tool prefetch` holds for one archive does not grow with the archive's unpacked
//! size. A counting global allocator over the system one tracks the bytes live, and the test runs
//! the tool on two npm archives that differ only in the size of the files it does not copy,
//! comparing the peak of each run above the level before it. The archives are built here, and a
//! transport double hands their packed bodies over in chunks without allocating.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::ffi::OsString;
use std::fs;
use std::io::Write as _;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use flate2::Compression;
use flate2::write::GzEncoder;
use mintswarm_runner::tool::dependencies::prefetch;
use mintswarm_runner::tool::dependencies::transport::{Method, Sink, Transport, TransportError};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha512};

/// The bytes allocated and not yet freed.
static LIVE: AtomicUsize = AtomicUsize::new(0);
/// The most bytes live at once since the last reset.
static PEAK: AtomicUsize = AtomicUsize::new(0);

/// The system allocator, counting the bytes live.
struct Counting;

impl Counting {
    fn grew(size: usize) {
        let live = LIVE.fetch_add(size, Ordering::SeqCst) + size;
        PEAK.fetch_max(live, Ordering::SeqCst);
    }

    fn shrank(size: usize) {
        LIVE.fetch_sub(size, Ordering::SeqCst);
    }
}

#[expect(
    unsafe_code,
    reason = "a global allocator is an unsafe trait, and this one only counts for System"
)]
// SAFETY: every method passes its arguments unchanged to `System`, which upholds the
// `GlobalAlloc` contract, and only adds to or subtracts from two atomic counters, which neither
// allocates nor touches the memory.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's guarantees on `layout` are passed on unchanged.
        let pointer = unsafe { System.alloc(layout) };
        if !pointer.is_null() {
            Self::grew(layout.size());
        }
        pointer
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: as for `alloc`.
        let pointer = unsafe { System.alloc_zeroed(layout) };
        if !pointer.is_null() {
            Self::grew(layout.size());
        }
        pointer
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        // SAFETY: `pointer` was allocated by this allocator, so by `System`, with `layout`.
        unsafe { System.dealloc(pointer, layout) };
        Self::shrank(layout.size());
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: `pointer` was allocated by `System` with `layout`, and the caller's guarantees
        // on `new_size` are passed on unchanged.
        let moved = unsafe { System.realloc(pointer, layout, new_size) };
        if !moved.is_null() {
            Self::grew(new_size);
            Self::shrank(layout.size());
        }
        moved
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// The most bytes live at once while `run` runs, above the level before it.
fn peak_of(run: impl FnOnce()) -> usize {
    let before = LIVE.load(Ordering::SeqCst);
    PEAK.store(before, Ordering::SeqCst);
    run();
    PEAK.load(Ordering::SeqCst).saturating_sub(before)
}

const MIB: usize = 1024 * 1024;
/// The package both archives are, and its registry URLs.
const NAME: &str = "big-tool";
const VERSION: &str = "1.0.0";
const PACKUMENT: &str = "https://registry.npmjs.org/big-tool";
const TARBALL: &str = "https://registry.npmjs.org/big-tool/-/big-tool-1.0.0.tgz";
/// The manifest, with an install script, and the script it runs.
const MANIFEST: &[u8] =
    b"{\"name\": \"big-tool\", \"scripts\": {\"install\": \"node install.js\"}}\n";
const SCRIPT: &[u8] = b"console.log(\"installed\");\n";

/// A 512-byte ustar header of a regular file with a correct checksum.
fn header(name: &str, size: usize) -> [u8; 512] {
    let mut block = [0u8; 512];
    block[..name.len()].copy_from_slice(name.as_bytes());
    block[100..108].copy_from_slice(b"0000644\0");
    block[108..116].copy_from_slice(b"0000000\0");
    block[116..124].copy_from_slice(b"0000000\0");
    block[124..136].copy_from_slice(format!("{size:011o}\0").as_bytes());
    block[136..148].copy_from_slice(b"00000000000\0");
    block[156] = b'0';
    block[257..263].copy_from_slice(b"ustar\0");
    block[263..265].copy_from_slice(b"00");
    block[148..156].copy_from_slice(b"        ");
    let sum: u32 = block.iter().map(|byte| u32::from(*byte)).sum();
    block[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    block
}

/// Pseudo-random bytes, which gzip cannot shrink.
struct Noise(u64);

impl Noise {
    fn fill(&mut self, out: &mut [u8]) {
        for chunk in out.chunks_mut(8) {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            chunk.copy_from_slice(&self.0.to_le_bytes()[..chunk.len()]);
        }
    }
}

/// A tarball written into a gzip stream as it is built, so that the unpacked stream is never
/// held whole.
struct Builder(GzEncoder<Vec<u8>>);

impl Builder {
    /// A file of `size` bytes, each chunk of at most 64 KiB filled by `fill`.
    fn file(&mut self, name: &str, size: usize, mut fill: impl FnMut(&mut [u8])) {
        self.0
            .write_all(&header(&format!("package/{name}"), size))
            .unwrap();
        let mut chunk = vec![0u8; 64 * 1024];
        let mut left = size;
        while left > 0 {
            let part = &mut chunk[..left.min(64 * 1024)];
            fill(part);
            self.0.write_all(part).unwrap();
            left -= part.len();
        }
        self.0
            .write_all(&vec![0u8; size.next_multiple_of(512) - size])
            .unwrap();
    }

    /// The gzipped tarball, with the tar end.
    fn finish(mut self) -> Vec<u8> {
        self.0.write_all(&[0u8; 1024]).unwrap();
        self.0.finish().unwrap()
    }
}

/// An npm archive with the manifest, 64 files of `each` bytes that are not copied, one large
/// file of `zeros` NULs then `noise` pseudo-random bytes, and the install script last.
fn archive(each: usize, zeros: usize, noise: usize) -> Vec<u8> {
    let mut builder = Builder(GzEncoder::new(Vec::new(), Compression::fast()));
    builder.file("package.json", MANIFEST.len(), |out| {
        out.copy_from_slice(MANIFEST);
    });
    for number in 0..64u8 {
        builder.file(&format!("data/{number}.bin"), each, |out| out.fill(number));
    }
    let mut written = 0;
    let mut random = Noise(0x2545_f491_4f6c_dd1d);
    builder.file("large.bin", zeros + noise, |out| {
        for byte in out.iter_mut() {
            *byte = 0;
        }
        let start = written;
        written += out.len();
        if written > zeros {
            let from = zeros.saturating_sub(start);
            random.fill(&mut out[from..]);
        }
    });
    builder.file("install.js", SCRIPT.len(), |out| {
        out.copy_from_slice(SCRIPT)
    });
    builder.finish()
}

/// The registry double: the packument by request, and the tarball handed over in chunks of a
/// body prepared before the run.
struct Registry {
    packument: Vec<u8>,
    tarball: Vec<u8>,
}

impl Transport for Registry {
    fn request(
        &self,
        method: Method,
        url: &str,
        _cap: usize,
        _body: Option<&[u8]>,
    ) -> Result<Vec<u8>, TransportError> {
        assert_eq!((method, url), (Method::Get, PACKUMENT));
        Ok(self.packument.clone())
    }

    fn download(&self, url: &str, cap: u64, sink: &mut Sink<'_>) -> Result<(), TransportError> {
        assert_eq!(url, TARBALL);
        assert!(self.tarball.len() as u64 <= cap);
        for chunk in self.tarball.chunks(64 * 1024) {
            sink(chunk).map_err(TransportError::Sink)?;
        }
        Ok(())
    }
}

/// Runs the tool on `tarball` in a new directory, asserts that the package was fetched with its
/// install script copied, and gives the peak of the run.
fn peak_of_prefetch(tarball: Vec<u8>) -> usize {
    let root = tempfile::tempdir().unwrap();
    let out = root.path().join("out");
    fs::create_dir(&out).unwrap();
    let integrity = format!("sha512-{}", STANDARD.encode(Sha512::digest(&tarball)));
    let entry = json!({
        "ecosystem": "npm",
        "lockfile": "pnpm-lock.yaml",
        "name": NAME,
        "version": VERSION,
        "source": "registry",
        "registry": true,
        "checksum": null,
        "integrity": integrity,
        "direct": true,
        "previous": [],
    });
    fs::write(
        out.join("packages.json"),
        json!({ "packages": [entry] }).to_string(),
    )
    .unwrap();
    let release = json!({
        "name": NAME,
        "version": VERSION,
        "dist": {"tarball": TARBALL},
        "scripts": {"install": "node install.js"},
    });
    let packument = json!({ "name": NAME, "versions": { VERSION: release } });
    let registry = Registry {
        packument: packument.to_string().into_bytes(),
        tarball,
    };
    let argv: Vec<OsString> = ["--dir", "out"].iter().map(OsString::from).collect();
    let (mut stdout, mut stderr) = (Vec::with_capacity(4096), Vec::with_capacity(4096));
    let mut ok = false;
    let peak = peak_of(|| {
        ok = prefetch::run(&argv, root.path(), &mut stdout, &mut stderr, &registry).is_ok();
    });
    assert!(ok, "{}", String::from_utf8_lossy(&stderr));
    assert_fetched(&out);
    peak
}

/// Asserts that the package under `out` was fetched with its manifest and install script.
fn assert_fetched(out: &Path) {
    let record: Value =
        serde_json::from_str(&fs::read_to_string(out.join("prefetch.json")).unwrap()).unwrap();
    assert_eq!(record["packages"][0]["status"], "fetched", "{record}");
    let package = out.join("npm").join(format!("{NAME}@{VERSION}"));
    assert_eq!(fs::read(package.join("files/1.txt")).unwrap(), MANIFEST);
    assert_eq!(fs::read(package.join("files/2.txt")).unwrap(), SCRIPT);
}

#[test]
fn peak_memory_does_not_grow_with_the_archive() {
    let small = archive(1024, MIB, 0);
    let large = archive(MIB, 200 * MIB, 32 * MIB);
    let small_peak = peak_of_prefetch(small);
    let large_peak = peak_of_prefetch(large);
    assert!(
        large_peak <= small_peak + MIB,
        "the peak grew from {small_peak} to {large_peak} bytes"
    );
}
