//! Any bytes, read as a package: the reader may return errors, but must never
//! panic, overflow, or read or allocate without bound.

#![no_main]

use std::io::Cursor;

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(mut package) = hpkg::Package::from_reader(Cursor::new(data)) else { return };
    if let Ok(attributes) = package.package_attributes() {
        for attribute in &attributes {
            if let hpkg::Value::Raw(raw) = &attribute.value {
                let _ = package.read_raw(raw);
            }
        }
    }
    if let Ok(toc) = package.toc() {
        for attribute in &toc {
            for child in &attribute.children {
                if let hpkg::Value::Raw(raw) = &child.value {
                    let _ = package.read_raw(raw);
                }
            }
        }
    }
    let _ = package.toc_entries();
});
