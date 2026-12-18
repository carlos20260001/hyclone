//! Any bytes, read as a `PackageFSActivationChangeRequest` a guest placed in
//! its memory (the package ioctl `CHANGE_ACTIVATION`): the first eight
//! bytes are the address the request sits at, the rest the request. The
//! parser must never panic or read outside the request, and every name it
//! accepts must come from inside the request, without its NUL.

#![no_main]

use hyclone_server_core::fuzzing::activation_changes;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Some((address, request)) = data.split_first_chunk::<8>() else {
        return;
    };
    let address = i64::from_le_bytes(*address);
    let Ok(names) = activation_changes(request, address) else {
        return;
    };
    for name in names {
        assert!(name.len() < request.len(), "a name longer than the request");
        assert!(!name.contains(&0), "a name with its NUL inside");
        assert!(
            request.windows(name.len().max(1)).any(|w| name.is_empty() || w == name),
            "a name that is not in the request"
        );
    }
});
