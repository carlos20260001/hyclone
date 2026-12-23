//! The loader's ELF checks (`hyclone_loader_core::elf`) on arbitrary
//! bytes: whether a file is a guest executable, its loadable segments and
//! the image layout runtime_loader is registered with. Nothing may panic.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = hyclone_loader_core::elf::is_guest_executable(data);
    if let Some(segments) = hyclone_loader_core::elf::load_segments(data) {
        let _ = hyclone_loader_core::elf::image_layout(&segments);
    }
});
