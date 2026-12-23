# Fence `unsafe` in one `sys` module behind narrow safe wrappers, each with a SAFETY comment

## Don't

```rust
// in a logic module, the raw descriptor escaping to the caller
pub fn open_at(dir: RawFd, name: &CStr) -> RawFd {
    unsafe { libc::openat(dir, name.as_ptr(), libc::O_RDONLY) }
}
```

## Do instead

```rust
// lib.rs of every logic crate:   #![forbid(unsafe_code)]
// sys.rs, the one module allowed unsafe:
pub(crate) fn open_at(dir: BorrowedFd<'_>, name: &CStr) -> io::Result<OwnedFd> {
    // SAFETY: `dir` is open for the borrow and `name` is NUL-terminated;
    // openat reads nothing else.
    let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC) };
    if fd < 0 { return Err(io::Error::last_os_error()) }
    // SAFETY: `fd` was just returned by openat and nobody else owns it.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}
```

Also: `unsafe_op_in_unsafe_fn` and `clippy::undocumented_unsafe_blocks`
denied; an inventory of the `unsafe` blocks with their count, updated in
the commit that changes it; each SAFETY comment re-checked by someone other
than its author; a fuzz target for every parser of untrusted input.

## Why

The safe wrapper is the unit that is audited; when `unsafe` is spread
through logic code, nobody can say what the invariants are or how many
blocks depend on them. Found here: the policy in
[ARCHITECTURE.md §5.1](../ARCHITECTURE.md#51-unsafe-policy); `unsafe impl`
reviewed ([pass 2](../ANTIPATTERNS.md#pass-2--2026-12-09)); dead code removed with its block
([pass 28](../ANTIPATTERNS.md#pass-28--2026-12-12)); no `unsafe` outside `sys.rs` ([pass 35](../ANTIPATTERNS.md#pass-35--2026-12-21)).

## Sources

- The Rust book, a safe abstraction over unsafe code: https://doc.rust-lang.org/book/ch20-01-unsafe-rust.html#creating-a-safe-abstraction-over-unsafe-code
- The Rustonomicon, working with unsafe: https://doc.rust-lang.org/nomicon/working-with-unsafe.html
- rustc lints `unsafe_code`, `unsafe_op_in_unsafe_fn`: https://doc.rust-lang.org/rustc/lints/listing/allowed-by-default.html#unsafe-code
- Clippy `undocumented_unsafe_blocks`, `multiple_unsafe_ops_per_block` (restriction): https://rust-lang.github.io/rust-clippy/master/index.html#undocumented_unsafe_blocks
- Rust Fuzz Book, cargo-fuzz: https://rust-fuzz.github.io/book/cargo-fuzz.html
- Found here: [pass 1](../ANTIPATTERNS.md#pass-1--2026-12-09-4b3b120), [pass 2](../ANTIPATTERNS.md#pass-2--2026-12-09), [pass 28](../ANTIPATTERNS.md#pass-28--2026-12-12), [pass 35](../ANTIPATTERNS.md#pass-35--2026-12-21)
