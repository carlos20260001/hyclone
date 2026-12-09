//! Any bytes, read as a package: the reader may return errors, but must never
//! panic, overflow, or read or allocate without bound.

#![no_main]

use std::io::{Read, Seek};

use libfuzzer_sys::fuzz_target;

/// Reads the raw data of every attribute in `attributes`, at every depth
/// (files inside directories, their extended attributes, and so on).
fn read_all<R: Read + Seek>(package: &mut hpkg::Package<R>, attributes: &[hpkg::Attribute]) {
    for attribute in attributes {
        if let hpkg::Value::Raw(raw) = &attribute.value {
            let _ = package.read_raw(raw);
        }
        read_all(package, &attribute.children);
    }
}

fuzz_target!(|data: &[u8]| {
    let Ok(mut package) = hpkg::Package::from_reader(std::io::Cursor::new(data)) else {
        return;
    };
    if let Ok(attributes) = package.package_attributes() {
        read_all(&mut package, &attributes);
    }
    if let Ok(toc) = package.toc() {
        read_all(&mut package, &toc);
        // The check the C++ front end relies on (hyclone-server-ffi).
        let _ = hpkg::validate_toc(&toc);
    }
    let _ = package.toc_entries();
});
