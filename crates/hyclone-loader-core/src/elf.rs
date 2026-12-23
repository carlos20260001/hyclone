//! Is a file a guest executable? (`loader_exec.cpp:IsHaikuExecutable`,
//! over `loader_elf.cpp`.)
//!
//! A guest image has an object symbol `_gSharedObjectHaikuVersion`, which
//! host ELF files do not. The file is untrusted input: every offset, size
//! and count is checked against the file, and anything malformed is
//! answered "not a guest executable" (the C++ code called `exit(202)` for
//! some and read past its mapping for others). Fuzzed by
//! `fuzz/fuzz_targets/loader_elf.rs`.

/// Where the parser reads: a file (`read_at`) or bytes in memory.
pub trait Source {
    /// The size of the source.
    fn size(&self) -> u64;
    /// `len` bytes at `offset`, or `None` if they are not all there.
    fn read(&self, offset: u64, len: usize) -> Option<Vec<u8>>;
}

impl Source for [u8] {
    fn size(&self) -> u64 {
        u64::try_from(self.len()).unwrap_or(u64::MAX)
    }

    fn read(&self, offset: u64, len: usize) -> Option<Vec<u8>> {
        let start = usize::try_from(offset).ok()?;
        self.get(start..start.checked_add(len)?).map(<[u8]>::to_vec)
    }
}

impl Source for std::fs::File {
    fn size(&self) -> u64 {
        self.metadata().map(|m| m.len()).unwrap_or(0)
    }

    fn read(&self, offset: u64, len: usize) -> Option<Vec<u8>> {
        use std::os::unix::fs::FileExt;
        let mut buf = vec![0u8; len];
        self.read_exact_at(&mut buf, offset).ok()?;
        Some(buf)
    }
}

/// The most the parser reads of one table (section headers, a string or a
/// symbol table). Larger tables are not a guest executable's.
pub const MAX_TABLE: usize = 64 << 20;

const SHT_SYMTAB: u32 = 2;
const SHT_STRTAB: u32 = 3;
const SHT_DYNSYM: u32 = 11;
const STT_OBJECT: u8 = 1;
const SYM_SIZE: u64 = 24;
const MARKER: &[u8] = b"_gSharedObjectHaikuVersion";

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(
        bytes.get(at..at.checked_add(2)?)?.try_into().ok()?,
    ))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        bytes.get(at..at.checked_add(4)?)?.try_into().ok()?,
    ))
}

fn u64_at(bytes: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(
        bytes.get(at..at.checked_add(8)?)?.try_into().ok()?,
    ))
}

/// One section header's fields the check needs.
#[derive(Debug, Clone, Copy)]
struct Section {
    name: u32,
    kind: u32,
    offset: u64,
    size: u64,
    entsize: u64,
}

fn read_table<S: Source + ?Sized>(src: &S, offset: u64, size: u64) -> Option<Vec<u8>> {
    let len = usize::try_from(size).ok()?;
    if len > MAX_TABLE || offset.checked_add(size)? > src.size() {
        return None;
    }
    src.read(offset, len)
}

/// The section headers of a little-endian 64-bit ELF file.
fn sections<S: Source + ?Sized>(src: &S) -> Option<Vec<Section>> {
    let header = src.read(0, 64)?;
    // "\x7fELF", 64-bit, little-endian: the only guest images there are.
    if header.get(..6)? != b"\x7fELF\x02\x01" {
        return None;
    }
    let shoff = u64_at(&header, 0x28)?;
    let shentsize = u16_at(&header, 0x3a)?;
    let shnum = u16_at(&header, 0x3c)?;
    if shoff == 0 || shentsize < 64 {
        return None;
    }
    let table = read_table(
        src,
        shoff,
        u64::from(shentsize).checked_mul(u64::from(shnum))?,
    )?;
    (0..usize::from(shnum))
        .map(|i| {
            let at = i.checked_mul(usize::from(shentsize))?;
            Some(Section {
                name: u32_at(&table, at)?,
                kind: u32_at(&table, at.checked_add(4)?)?,
                offset: u64_at(&table, at.checked_add(0x18)?)?,
                size: u64_at(&table, at.checked_add(0x20)?)?,
                entsize: u64_at(&table, at.checked_add(0x38)?)?,
            })
        })
        .collect()
}

/// The NUL-terminated string at `at` in `table`.
fn string_at(table: &[u8], at: u32) -> Option<&[u8]> {
    let rest = table.get(usize::try_from(at).ok()?..)?;
    rest.get(..rest.iter().position(|&b| b == 0)?)
}

/// Whether the ELF file in `src` is a guest image.
pub fn is_guest_executable<S: Source + ?Sized>(src: &S) -> bool {
    check(src).unwrap_or(false)
}

fn check<S: Source + ?Sized>(src: &S) -> Option<bool> {
    let sections = sections(src)?;
    let header = src.read(0, 64)?;
    let shstrndx = usize::from(u16_at(&header, 0x3e)?);
    let names = sections.get(shstrndx)?;
    let names = read_table(src, names.offset, names.size)?;
    // As GetElfStringTable: ".strtab", else ".dynstr".
    let strtab = [&b".strtab"[..], b".dynstr"].iter().find_map(|wanted| {
        sections
            .iter()
            .find(|s| s.kind == SHT_STRTAB && string_at(&names, s.name) == Some(wanted))
    })?;
    // As GetElfSymbolTable: the last SHT_SYMTAB, else the last SHT_DYNSYM,
    // with 24-byte entries.
    let symtab = [SHT_SYMTAB, SHT_DYNSYM].iter().find_map(|&kind| {
        sections
            .iter()
            .rev()
            .find(|s| s.kind == kind && s.entsize == SYM_SIZE)
    })?;
    let strings = read_table(src, strtab.offset, strtab.size)?;
    let symbols = read_table(src, symtab.offset, symtab.size)?;
    let found = symbols.as_chunks::<24>().0.iter().any(|sym| {
        let info = sym.get(4).copied().unwrap_or(0);
        info & 0xf == STT_OBJECT
            && u32_at(sym, 0).and_then(|name| string_at(&strings, name)) == Some(MARKER)
    });
    Some(found)
}

/// `PT_LOAD`.
const PT_LOAD: u32 = 1;
/// `PF_W`.
const PF_W: u32 = 2;

/// A loadable segment's fields the image registration needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Segment {
    /// Its address relative to the image's base.
    pub vaddr: u64,
    /// Its size in memory.
    pub memsz: u64,
    /// Whether it is writable.
    pub writable: bool,
}

/// The `PT_LOAD` segments of a little-endian 64-bit ELF file, by address.
pub fn load_segments<S: Source + ?Sized>(src: &S) -> Option<Vec<Segment>> {
    let header = src.read(0, 64)?;
    if header.get(..6)? != b"\x7fELF\x02\x01" {
        return None;
    }
    let phoff = u64_at(&header, 0x20)?;
    let phentsize = u16_at(&header, 0x36)?;
    let phnum = u16_at(&header, 0x38)?;
    if phentsize < 56 {
        return None;
    }
    let table = read_table(
        src,
        phoff,
        u64::from(phentsize).checked_mul(u64::from(phnum))?,
    )?;
    let mut segments = Vec::new();
    for i in 0..usize::from(phnum) {
        let at = i.checked_mul(usize::from(phentsize))?;
        if u32_at(&table, at)? != PT_LOAD {
            continue;
        }
        segments.push(Segment {
            vaddr: u64_at(&table, at.checked_add(0x10)?)?,
            memsz: u64_at(&table, at.checked_add(0x28)?)?,
            writable: u32_at(&table, at.checked_add(4)?)? & PF_W != 0,
        });
    }
    segments.sort_by_key(|s| s.vaddr);
    Some(segments)
}

/// The text and data of an image as `register_image` reports them
/// (`loader_runtime.cpp`): the read-only segments contiguous from the
/// start are the text; the first writable segment and those contiguous
/// with it the data, as (offset from the base, size). The C++ loader
/// added the later data segments' sizes to the text's.
pub fn image_layout(segments: &[Segment]) -> Option<(u64, Option<(u64, u64)>)> {
    if segments.first()?.vaddr != 0 {
        return None;
    }
    let mut text = 0u64;
    let mut last = 0u64;
    let mut rest = segments.iter().peekable();
    while let Some(s) = rest.next_if(|s| !s.writable && s.vaddr == last) {
        last = last.checked_add(s.memsz)?;
        text = text.checked_add(s.memsz)?;
    }
    while rest.next_if(|s| !s.writable).is_some() {}
    let data = match rest.next() {
        None => None,
        Some(first) => {
            let mut end = first.vaddr.checked_add(first.memsz)?;
            let mut size = first.memsz;
            while let Some(s) = rest.next_if(|s| s.writable && s.vaddr == end) {
                end = end.checked_add(s.memsz)?;
                size = size.checked_add(s.memsz)?;
            }
            Some((first.vaddr, size))
        }
    };
    Some((text, data))
}

#[cfg(test)]
#[allow(
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    reason = "test code builds fixed images"
)]
pub(crate) mod tests {
    use super::*;

    /// A minimal ELF image: null section, .shstrtab, .strtab, .symtab with
    /// one symbol named `name` of type `kind`.
    pub fn image(name: &[u8], kind: u8) -> Vec<u8> {
        let shstr = b"\0.shstrtab\0.strtab\0.symtab\0".to_vec();
        let mut strtab = vec![0u8];
        strtab.extend_from_slice(name);
        strtab.push(0);
        let mut sym = vec![0u8; 24];
        sym.extend_from_slice(&1u32.to_le_bytes());
        sym.push(kind);
        sym.extend_from_slice(&[0u8; 19]);
        let mut out = vec![0u8; 64];
        out[..6].copy_from_slice(b"\x7fELF\x02\x01");
        let shstr_off = out.len();
        out.extend(&shstr);
        let str_off = out.len();
        out.extend(&strtab);
        let sym_off = out.len();
        out.extend(&sym);
        let shoff = out.len();
        let section = |name: u32, kind: u32, off: usize, size: usize, entsize: u64| {
            let mut s = vec![0u8; 64];
            s[0..4].copy_from_slice(&name.to_le_bytes());
            s[4..8].copy_from_slice(&kind.to_le_bytes());
            s[0x18..0x20].copy_from_slice(&(off as u64).to_le_bytes());
            s[0x20..0x28].copy_from_slice(&(size as u64).to_le_bytes());
            s[0x38..0x40].copy_from_slice(&entsize.to_le_bytes());
            s
        };
        let mut table = section(0, 0, 0, 0, 0);
        table.extend(section(1, SHT_STRTAB, shstr_off, shstr.len(), 0));
        table.extend(section(11, SHT_STRTAB, str_off, strtab.len(), 0));
        table.extend(section(19, SHT_SYMTAB, sym_off, sym.len(), 24));
        out.extend(table);
        out[0x28..0x30].copy_from_slice(&(shoff as u64).to_le_bytes());
        out[0x3a..0x3c].copy_from_slice(&64u16.to_le_bytes());
        out[0x3c..0x3e].copy_from_slice(&4u16.to_le_bytes());
        out[0x3e..0x40].copy_from_slice(&1u16.to_le_bytes());
        out
    }

    #[test]
    fn the_marker_symbol_makes_a_guest_image() {
        assert!(is_guest_executable(&image(MARKER, STT_OBJECT)[..]));
        assert!(!is_guest_executable(&image(MARKER, 2)[..]));
        assert!(!is_guest_executable(&image(b"main", STT_OBJECT)[..]));
        assert!(!is_guest_executable(&b"#!/bin/sh\n"[..]));
    }

    #[test]
    fn layout_of_text_and_data() {
        let seg = |vaddr, memsz, writable| Segment {
            vaddr,
            memsz,
            writable,
        };
        assert_eq!(
            image_layout(&[
                seg(0, 0x100, false),
                seg(0x100, 0x50, false),
                seg(0x1000, 8, true),
                seg(0x1008, 8, true)
            ]),
            Some((0x150, Some((0x1000, 16))))
        );
        assert_eq!(image_layout(&[seg(0, 0x100, false)]), Some((0x100, None)));
        assert_eq!(image_layout(&[seg(5, 1, false)]), None);
        assert_eq!(load_segments(&b"\x7fELF\x02\x01"[..]), None);
    }

    #[test]
    fn every_truncation_is_refused_without_a_panic() {
        let full = image(MARKER, STT_OBJECT);
        for len in 0..full.len() {
            let _ = is_guest_executable(&full[..len]);
        }
        let mut bad = full.clone();
        bad[0x3c] = 0xff;
        assert!(!is_guest_executable(&bad[..]));
    }
}
