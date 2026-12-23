# Use `Option`, enums and `Result`, not sentinel values, bool parameters or status codes

## Don't

```rust
fn area_for(&self, addr: usize) -> i32 { /* -1 when there is none */ }
fn unlink_at(dir: &Dir, name: &CStr, directory: bool);  // unlink_at(d, n, true)?
fn handle(args: &Args) -> i32 { if bad(args) { return B_BAD_VALUE } B_OK }
```

## Do instead

```rust
fn area_for(&self, addr: usize) -> Option<AreaId>;
enum Unlink { File, Directory }
fn unlink_at(dir: &Dir, name: &CStr, kind: Unlink);
#[repr(transparent)] pub struct Status(NonZeroI32);    // Err(B_OK) cannot exist
fn handle(args: &Args) -> Result<(), Status> { check(args)?; Ok(()) }
// the wire word is made from the Result in one place
```

## Why

A sentinel is a value the type allows but the code must remember to test;
a bool argument says nothing at the call site. `Option` and enums make the
compiler check every case, and a non-zero newtype makes `Option<Status>`
cost no space. Found here: status codes and `-1` for "unknown"
([pass 2](../ANTIPATTERNS.md#pass-2--2026-12-09)), `Status` over `NonZeroI32` ([pass 3](../ANTIPATTERNS.md#pass-3--2026-12-09)); C++
sentinels and flags still in the kernel ([O8](../ANTIPATTERNS.md#open-findings)).

## Sources

- The Rust book, `Option`: https://doc.rust-lang.org/book/ch06-01-defining-an-enum.html
- The Rust book, `Result` and `?`: https://doc.rust-lang.org/book/ch09-02-recoverable-errors-with-result.html
- API Guidelines, C-CUSTOM-TYPE: https://rust-lang.github.io/api-guidelines/type-safety.html#c-custom-type
- Clippy `fn_params_excessive_bools` (pedantic): https://rust-lang.github.io/rust-clippy/master/index.html#fn_params_excessive_bools
- Found here: [pass 2](../ANTIPATTERNS.md#pass-2--2026-12-09), [pass 3](../ANTIPATTERNS.md#pass-3--2026-12-09), [Open findings](../ANTIPATTERNS.md#open-findings) O8
