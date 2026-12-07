//! The canonical dump format shared with `xtask/cpp/hpkg_dump.cpp`.

use std::{
    fmt::Write,
    io::{Read, Seek},
};

use hpkg::{Attribute, Error, Package, Value};

fn fnv1a(data: &[u8]) -> u64 {
    data.iter().fold(0xcbf2_9ce4_8422_2325u64, |hash, &b| {
        (hash ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

fn dump_list<R: Read + Seek>(
    package: &mut Package<R>,
    attributes: &[Attribute],
    depth: usize,
    out: &mut String,
) -> Result<(), Error> {
    for attribute in attributes {
        let indent = " ".repeat(depth * 2);
        let name = attribute.id.name();
        match &attribute.value {
            Value::Int(v) => writeln!(out, "{indent}{name} int {}", v.as_u64()).unwrap(),
            Value::String(s) => {
                let hex: String = s.iter().map(|b| format!("{b:02x}")).collect();
                writeln!(out, "{indent}{name} str {hex}").unwrap();
            }
            Value::Raw(raw) => {
                let data = package.read_raw(raw)?;
                writeln!(
                    out,
                    "{indent}{name} raw {} {:016x}",
                    data.len(),
                    fnv1a(&data)
                )
                .unwrap();
            }
        }
        dump_list(package, &attribute.children, depth + 1, out)?;
    }
    Ok(())
}

/// The package's attributes and TOC in the canonical dump format.
pub fn dump<R: Read + Seek>(package: &mut Package<R>) -> Result<String, Error> {
    let mut out = String::from("== attributes\n");
    let attributes = package.package_attributes()?;
    dump_list(package, &attributes, 0, &mut out)?;
    out.push_str("== toc\n");
    let toc = package.toc()?;
    dump_list(package, &toc, 0, &mut out)?;
    Ok(out)
}
