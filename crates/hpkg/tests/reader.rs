//! The reader against the C++ reader's view of a real package, and against
//! damaged and hostile copies of it.
//!
//! `fixtures/tipster-1.1.1-1-x86_64.hpkg` is the test package the C++ reader
//! ships (`libhpkg/tests/`, sha256 549f8cb5…ffc1). `fixtures/tipster.dump` is
//! what the C++ reader prints for it (`xtask/run.sh fixtures`), frozen and
//! pinned in `fixtures/PINNED.sha256`. Real packages are compared with
//! their frozen libhpkg dumps (`fixtures/dumps/`) by `tests/hpkg/parity.sh`.

mod common;

use std::io::Cursor;

use hpkg::{Compression, EntryKind, Error, Package, Part};

const PACKAGE: &[u8] = include_bytes!("fixtures/tipster-1.1.1-1-x86_64.hpkg");
const CPP_DUMP: &str = include_str!("fixtures/tipster.dump");

fn open(bytes: &[u8]) -> Result<Package<Cursor<&[u8]>>, Error> {
    Package::from_reader(Cursor::new(bytes))
}

#[test]
fn same_dump_as_the_cpp_reader() {
    let mut package = open(PACKAGE).unwrap();
    assert_same_lines(
        &common::dump(&mut package).unwrap(),
        CPP_DUMP,
        "the dump (against the C++ reader's)",
    );
}

/// The compressed golden `tests/hpkg/parity.sh` checks the test package
/// against is this test's dump, so the two goldens cannot drift apart.
#[test]
fn the_parity_golden_is_the_same_dump() {
    let stored = include_bytes!("fixtures/dumps/tipster-1.1.1-1-x86_64.hpkg.dump.deflate");
    let golden = miniz_oxide::inflate::decompress_to_vec_with_limit(stored, 1 << 24).unwrap();
    assert_same_lines(
        std::str::from_utf8(&golden).unwrap(),
        CPP_DUMP,
        "the parity golden (against tipster.dump)",
    );
}

#[test]
fn header_and_entries() {
    let mut package = open(PACKAGE).unwrap();
    assert_eq!(package.header().compression, Compression::Zlib);

    let attributes = package.package_attributes().unwrap();
    let name = attributes
        .iter()
        .find(|a| a.id == hpkg::AttributeId::PackageName)
        .unwrap();
    assert_eq!(name.as_bytes(), Some(&b"tipster"[..]));

    let entries = package.toc_entries().unwrap();
    let kinds: Vec<(&[u8], EntryKind)> = entries
        .iter()
        .map(|e| (e.name.as_slice(), e.kind))
        .collect();
    assert_eq!(
        kinds,
        [
            (&b"apps"[..], EntryKind::Directory),
            (b"data", EntryKind::Directory),
            (b".PackageInfo", EntryKind::File),
        ]
    );
}

/// Calls everything a caller of a package would, and requires a result or an
/// error: never a panic, never an out-of-bounds read.
fn exercise(bytes: &[u8]) {
    let Ok(mut package) = open(bytes) else { return };
    let _ = common::dump(&mut package);
    let _ = package.toc_entries();
}

#[test]
fn every_truncation_is_an_error_not_a_panic() {
    for length in 0..PACKAGE.len() {
        exercise(&PACKAGE[..length]);
    }
}

#[test]
fn byte_flips_are_errors_not_panics() {
    let mut bytes = PACKAGE.to_vec();
    // Every byte of the header and the first chunk, and a spread over the rest.
    let positions = (0..2048.min(bytes.len())).chain((2048..bytes.len()).step_by(7));
    for position in positions {
        for flip in [0x01u8, 0x80, 0xff] {
            bytes[position] ^= flip;
            exercise(&bytes);
            bytes[position] ^= flip;
        }
    }
}

#[test]
fn not_a_package() {
    assert!(matches!(open(b"not a package"), Err(Error::NotHpkg)));
    assert!(matches!(
        open(b""),
        Err(Error::Invalid {
            part: Part::Header,
            ..
        })
    ));
}

#[test]
#[should_panic(expected = "differs at line 2")]
fn a_dump_difference_names_its_line() {
    assert_same_lines("a\nb\nc", "a\nx\nc", "a dump");
}

#[test]
#[should_panic(expected = "got:      <end>")]
fn a_shorter_dump_is_a_difference() {
    assert_same_lines("a", "a\nb", "a dump");
}

/// Asserts that `actual` and `expected` have the same lines, reporting the
/// first line that differs (with its number) instead of two whole texts.
#[track_caller]
pub fn assert_same_lines(actual: &str, expected: &str, what: &str) {
    let (mut a, mut e) = (actual.lines(), expected.lines());
    let mut number = 1;
    loop {
        match (a.next(), e.next()) {
            (None, None) => return,
            (x, y) if x == y => number += 1,
            (x, y) => panic!(
                "{what} differs at line {number}:\n  got:      {}\n  expected: {}\n\
                 ({} lines against {})",
                x.unwrap_or("<end>"),
                y.unwrap_or("<end>"),
                actual.lines().count(),
                expected.lines().count()
            ),
        }
    }
}
