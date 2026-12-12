//! Hand-built packages that exercise the checks a real package never trips.

use std::io::Cursor;

use hpkg::{Error, Limit, Package, Part};

/// A minimal package: a header and an uncompressed heap holding `toc`
/// (preceded by an empty string table) and an empty attributes section.
fn package(toc: &[u8]) -> Vec<u8> {
    package_with_gap(toc, 0)
}

/// As [`package`], with `gap` bytes at the start of the heap, before the two
/// sections (where a real package keeps its files' data), so the heap can
/// span several chunks.
fn package_with_gap(toc: &[u8], gap: usize) -> Vec<u8> {
    // TOC section: string table (one NUL: no strings), then the attributes.
    let mut toc_section = vec![0u8];
    toc_section.extend_from_slice(toc);
    // Attributes section: empty string table, then the end tag.
    let attributes_section = [0u8, 0u8];
    let mut heap = vec![0u8; gap];
    heap.extend_from_slice(&toc_section);
    heap.extend_from_slice(&attributes_section);

    let mut file = Vec::new();
    file.extend_from_slice(b"hpkg");
    file.extend_from_slice(&80u16.to_be_bytes()); // header size
    file.extend_from_slice(&2u16.to_be_bytes()); // version
    file.extend_from_slice(&(80 + u64::try_from(heap.len()).unwrap()).to_be_bytes()); // total size
    file.extend_from_slice(&0u16.to_be_bytes()); // minor version
    file.extend_from_slice(&0u16.to_be_bytes()); // compression: none
    file.extend_from_slice(&65536u32.to_be_bytes()); // chunk size
    file.extend_from_slice(&(u64::try_from(heap.len()).unwrap()).to_be_bytes()); // stored heap
    file.extend_from_slice(&(u64::try_from(heap.len()).unwrap()).to_be_bytes()); // uncompressed heap
    file.extend_from_slice(&(u32::try_from(attributes_section.len()).unwrap()).to_be_bytes());
    file.extend_from_slice(&1u32.to_be_bytes()); // attributes string table length
    file.extend_from_slice(&0u32.to_be_bytes()); // attributes string count
    file.extend_from_slice(&0u32.to_be_bytes()); // reserved
    file.extend_from_slice(&(u64::try_from(toc_section.len()).unwrap()).to_be_bytes());
    file.extend_from_slice(&1u64.to_be_bytes()); // TOC string table length
    file.extend_from_slice(&0u64.to_be_bytes()); // TOC string count
    assert_eq!(file.len(), 80);
    file.extend_from_slice(&heap);
    file
}

/// One byte of a hand-encoded tag; the tags here are small enough.
fn tag_byte(value: u32) -> u8 {
    u8::try_from(value).unwrap()
}

/// A `dir:entry` with an inline string name: tag = id 0, type string (3),
/// inline encoding, plus one; then the name and its NUL; then the end tag.
fn directory_entry(name: &[u8]) -> Vec<u8> {
    let tag = 1 + (3 << 7);
    let mut toc = vec![tag_byte(tag & 0x7f) | 0x80, tag_byte(tag >> 7)];
    toc.extend_from_slice(name);
    toc.push(0);
    toc.push(0); // end of the TOC
    toc
}

fn entries(toc: &[u8]) -> Result<Vec<hpkg::Entry>, Error> {
    Package::from_reader(Cursor::new(package(toc)))?.toc_entries()
}

#[test]
fn an_uncompressed_package_reads() {
    // The C++ reader cannot read uncompressed heaps at all.
    let list = entries(&directory_entry(b"bin")).unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].name, b"bin");
}

#[test]
fn names_that_escape_are_refused() {
    for name in [&b".."[..], b".", b"../../etc", b"a/b", b"/abs"] {
        let result = entries(&directory_entry(name));
        assert!(
            matches!(result, Err(Error::UnsafeName(_))),
            "{name:?}: {result:?}"
        );
    }
}

#[test]
fn string_index_outside_the_table_is_refused() {
    // dir:entry whose name is string-table index 5 of an empty table. The
    // C++ reader indexes its vector unchecked here.
    let tag = 1 + (3 << 7) + (1 << 11);
    let mut toc = vec![tag_byte(tag & 0x7f) | 0x80, tag_byte(tag >> 7), 5, 0];
    toc.push(0);
    let result = entries(&toc);
    assert!(
        matches!(
            result,
            Err(Error::Invalid {
                part: Part::Attributes,
                ..
            })
        ),
        "{result:?}"
    );
}

#[test]
fn deep_nesting_is_refused() {
    // dir:entry "x" with children, nested far deeper than the limit.
    let tag = 1 + (3 << 7) + (1 << 10);
    let mut toc = Vec::new();
    for _ in 0..1000 {
        toc.extend_from_slice(&[tag_byte(tag & 0x7f) | 0x80, tag_byte(tag >> 7), b'x', 0]);
    }
    toc.extend(std::iter::repeat_n(0u8, 1001));
    let result = entries(&toc);
    assert!(
        matches!(result, Err(Error::LimitExceeded(Limit::Depth))),
        "{result:?}"
    );
}

#[test]
fn oversized_numbers_are_refused() {
    // A tag LEB128 longer than 64 bits.
    let mut toc = vec![0xffu8; 11];
    toc.push(0x01);
    toc.push(0);
    let result = entries(&toc);
    assert!(
        matches!(
            result,
            Err(Error::Invalid {
                part: Part::Attributes,
                ..
            })
        ),
        "{result:?}"
    );
}

#[test]
fn fuzz_regressions() {
    // Every input the fuzzer (fuzz/, target hpkg_package) found a problem
    // with is kept in fixtures/fuzz/ and must now be refused cleanly.
    // oom-e58e…: an 88-byte header claiming a ~2 GiB heap in 1-byte chunks
    // made the reader allocate a 4 GB chunk-size table before checking the
    // file's size.
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/fuzz");
    let mut checked = 0;
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let bytes = std::fs::read(&path).unwrap();
        let result = Package::from_reader(Cursor::new(bytes));
        assert!(result.is_err(), "{}: {result:?}", path.display());
        checked += 1;
    }
    assert!(checked > 0);
}

#[test]
fn a_huge_chunk_count_is_refused_before_allocating() {
    // 1-byte chunks over a 2 GiB heap: about 2^31 chunks. The chunk table
    // that would describe them does not fit the few bytes really there, so
    // this must fail cleanly, before any allocation sized by the count
    // (which would be about 100 GB and abort the process).
    let mut file = package(&directory_entry(b"bin"));
    file[20..24].copy_from_slice(&1u32.to_be_bytes()); // chunk size
    file[32..40].copy_from_slice(&u64::try_from(i32::MAX).unwrap().to_be_bytes()); // uncompressed heap
    assert!(Package::from_reader(Cursor::new(file)).is_err());
}

#[test]
fn an_uncompressed_heap_of_several_chunks_reads() {
    // The system's writer stores an uncompressed heap with no chunk-size
    // table (only compressed heaps have one); a reader that expects the
    // table takes the last data bytes for it. Three 64 KiB chunks here, with
    // the attributes section in the last.
    let file = package_with_gap(&directory_entry(b"bin"), 150_000);
    let mut package = Package::from_reader(Cursor::new(file)).unwrap();
    assert_eq!(package.toc_entries().unwrap()[0].name, b"bin");
    assert!(package.package_attributes().unwrap().is_empty());
}

#[test]
fn an_uncompressed_heap_must_be_stored_at_its_full_size() {
    let mut file = package_with_gap(&directory_entry(b"bin"), 150_000);
    // Stored heap one byte shorter than the uncompressed one.
    let stored = u64::from_be_bytes(file[24..32].try_into().unwrap());
    file[24..32].copy_from_slice(&(stored - 1).to_be_bytes());
    assert!(matches!(
        Package::from_reader(Cursor::new(file)),
        Err(Error::Invalid {
            part: Part::Heap,
            ..
        })
    ));
}

#[test]
fn bytes_after_a_string_table_are_refused() {
    // The TOC's string table is one NUL (no strings); one more byte after it,
    // inside the table's declared length, is refused as the system does.
    let mut file = package(&directory_entry(b"bin"));
    // TOC string table length (header bytes 64..72): 1 -> 2.
    file[64..72].copy_from_slice(&2u64.to_be_bytes());
    file[80 + 1] = b'x';
    let result = Package::from_reader(Cursor::new(file)).and_then(|mut p| p.toc_entries());
    assert!(
        matches!(
            result,
            Err(Error::Invalid {
                part: Part::Strings,
                ..
            })
        ),
        "{result:?}"
    );
}

#[test]
fn a_signed_integer_is_refused_where_the_format_wants_unsigned() {
    // dir:entry "f" with a file:type child (id 1) encoded as a signed (INT,
    // type 1) one-byte integer: tag = 1 + (id | type << 7 | encoding << 11).
    let entry = 1 + (3 << 7) + (1 << 10);
    let file_type = 1 + 1 + (1 << 7);
    let mut toc = vec![tag_byte(entry & 0x7f) | 0x80, tag_byte(entry >> 7), b'f', 0];
    toc.extend_from_slice(&[
        tag_byte(file_type & 0x7f) | 0x80,
        tag_byte(file_type >> 7),
        0,
    ]);
    toc.extend_from_slice(&[0, 0]); // end of the children, end of the TOC
    let result = entries(&toc);
    assert!(
        matches!(
            result,
            Err(Error::Invalid {
                part: Part::Attributes,
                ..
            })
        ),
        "{result:?}"
    );
}

/// A `dir:entry` "f" holding an attribute with id 120, which the format does
/// not define (an unsigned one-byte value), itself with a child.
fn entry_with_an_unknown_attribute() -> Vec<u8> {
    let entry = 1 + (3 << 7) + (1 << 10);
    let unknown = 1 + 120 + (2 << 7) + (1 << 10);
    let file_type = 1 + 1 + (2 << 7);
    let mut toc = vec![tag_byte(entry & 0x7f) | 0x80, tag_byte(entry >> 7), b'f', 0];
    toc.extend_from_slice(&[tag_byte(unknown & 0x7f) | 0x80, tag_byte(unknown >> 7), 7]);
    // The unknown attribute's child, then the end of its children.
    toc.extend_from_slice(&[
        tag_byte(file_type & 0x7f) | 0x80,
        tag_byte(file_type >> 7),
        1,
        0,
    ]);
    toc.extend_from_slice(&[0, 0]); // end of the entry's children, end of the TOC
    toc
}

#[test]
fn an_unknown_attribute_is_refused_at_the_known_minor_version() {
    let result = entries(&entry_with_an_unknown_attribute());
    assert!(
        matches!(
            result,
            Err(Error::Invalid {
                part: Part::Attributes,
                ..
            })
        ),
        "{result:?}"
    );
}

#[test]
fn an_unknown_attribute_of_a_newer_minor_version_is_skipped() {
    let mut file = package(&entry_with_an_unknown_attribute());
    // Minor version (header bytes 16..18): one newer than the reader knows.
    file[16..18].copy_from_slice(&(hpkg::FORMAT_MINOR_VERSION + 1).to_be_bytes());
    let list = Package::from_reader(Cursor::new(file))
        .and_then(|mut p| p.toc_entries())
        .unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].name, b"f");
    // The unknown attribute's child (a file:type of 1) went with it.
    assert_eq!(list[0].kind, hpkg::EntryKind::File);
}

/// Writes this file's hand-built packages, valid and hostile, as fuzzing
/// seeds into the directory `HPKG_FUZZ_SEEDS` names; without it, does
/// nothing. `fuzz/README.md` runs it before fuzzing, so every run starts from
/// the edge cases these tests know, as they are now.
#[test]
fn write_fuzz_seeds() {
    let Some(dir) = std::env::var_os("HPKG_FUZZ_SEEDS") else {
        return;
    };
    let dir = std::path::PathBuf::from(dir);
    std::fs::create_dir_all(&dir).unwrap();

    let mut huge_chunk_count = package(&directory_entry(b"bin"));
    huge_chunk_count[20..24].copy_from_slice(&1u32.to_be_bytes());
    huge_chunk_count[32..40].copy_from_slice(&u64::try_from(i32::MAX).unwrap().to_be_bytes());
    let mut newer_minor = package(&entry_with_an_unknown_attribute());
    newer_minor[16..18].copy_from_slice(&(hpkg::FORMAT_MINOR_VERSION + 1).to_be_bytes());

    let seeds: [(&str, Vec<u8>); 6] = [
        ("one-entry", package(&directory_entry(b"bin"))),
        ("escaping-name", package(&directory_entry(b".."))),
        (
            "three-chunks",
            package_with_gap(&directory_entry(b"bin"), 150_000),
        ),
        ("huge-chunk-count", huge_chunk_count),
        (
            "unknown-attribute",
            package(&entry_with_an_unknown_attribute()),
        ),
        ("unknown-attribute-newer-minor", newer_minor),
    ];
    for (name, bytes) in seeds {
        std::fs::write(dir.join(format!("hostile-{name}.hpkg")), bytes).unwrap();
    }
}
