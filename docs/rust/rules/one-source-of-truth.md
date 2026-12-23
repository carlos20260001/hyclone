# Write each shared definition once; generate the copies and assert they agree

## Don't

```rust
// must match include/ffi.h
pub const KIND_RAW_HEAP: u32 = 3;
#[repr(C)] pub struct Attribute { pub id: u32, pub kind: u32, pub value: u64 }
fn handles(call: Call) -> bool { matches!(call, A | B | C /* the 24 calls again */) }
```

## Do instead

```rust
mod c_header { include!("c_header.rs"); }  // generated from the header, checked in CI
const _: () = assert!(KIND_RAW_HEAP == c_header::KIND_RAW_HEAP);
const _: () = assert!(size_of::<Attribute>() == size_of::<c_header::attribute>());
const _: () = assert!(offset_of!(Attribute, value) == offset_of!(c_header::attribute, value));
const _: () = assert!(usize::BITS == 64);  // the wire words assume it
// dispatch returns Option: None means "not mine"; no second list to keep in step
```

## Why

Two copies with a comment saying "keep in step" drift, and across an FFI
boundary drift corrupts memory instead of failing. Generate one side from
the other, or assert equality at compile time, and check by mutation that
a change breaks the build. Found here: FFI constants and struct layout
([pass 20](../ANTIPATTERNS.md#pass-20--2026-12-11)), function signatures ([pass 21](../ANTIPATTERNS.md#pass-21--2026-12-11)), the word
size ([pass 22](../ANTIPATTERNS.md#pass-22--2026-12-11)), arm64 flag values checked against `libc`
([pass 20](../ANTIPATTERNS.md#pass-20--2026-12-11)), a list of calls repeating a `match` ([pass 29](../ANTIPATTERNS.md#pass-29--2026-12-13)).

## Sources

- bindgen user guide: https://rust-lang.github.io/rust-bindgen/
- std `mem::offset_of!`: https://doc.rust-lang.org/std/mem/macro.offset_of.html
- The Rust Reference, constant evaluation: https://doc.rust-lang.org/reference/const_eval.html
- Found here: [pass 20](../ANTIPATTERNS.md#pass-20--2026-12-11), [pass 21](../ANTIPATTERNS.md#pass-21--2026-12-11), [pass 22](../ANTIPATTERNS.md#pass-22--2026-12-11), [pass 29](../ANTIPATTERNS.md#pass-29--2026-12-13)
