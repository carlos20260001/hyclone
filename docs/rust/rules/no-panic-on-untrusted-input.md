# No panic reachable from untrusted input

## Don't

```rust
let name = &buf[off..off + len];          // out of range: panic
let total = header.count * header.size;   // overflow: panic (debug) or wrap
let share = total / guest_divisor;        // zero: panic
let deadline = Instant::now() + timeout;  // overflow: panic
let n: u32 = text.parse().unwrap();
std::thread::spawn(serve);                // the system refuses a thread: panic
```

## Do instead

```rust
let name = buf.get(off..off.checked_add(len).ok_or(Bad)?).ok_or(Bad)?;
let total = header.count.checked_mul(header.size).ok_or(TooBig)?;
let share = total.checked_div(guest_divisor).ok_or(B_BAD_VALUE)?;
let deadline = Instant::now().checked_add(timeout); // None: wait for ever
let n: u32 = text.parse().map_err(|_| Bad)?;
thread::Builder::new().stack_size(512 << 10).spawn(serve)?; // drop this one job
```

## Why

With `panic = "abort"` a panic ends the process, so one hostile input stops
service for everyone. Panics are for bugs, not for input. The restriction
lints `indexing_slicing`, `arithmetic_side_effects`, `unwrap_used`,
`expect_used` and `integer_division` work as a scan of the crates that read
untrusted data. For `unwrap` and `expect` outside input handling, see
[unwrap-only-for-invariants](unwrap-only-for-invariants.md). Found here: `thread::spawn` ([pass 3](../ANTIPATTERNS.md#pass-3--2026-12-09)), indexing
([pass 4](../ANTIPATTERNS.md#pass-4--2026-12-09)), time arithmetic ([pass 5](../ANTIPATTERNS.md#pass-5--2026-12-09)), division
([pass 6](../ANTIPATTERNS.md#pass-6--2026-12-09)), `parse` and UTF-8 ([pass 7](../ANTIPATTERNS.md#pass-7--2026-12-09)), the restriction
scan ([pass 26](../ANTIPATTERNS.md#pass-26--2026-12-12)); the S checklist's "No panic on guest input" in
[HARDENING.md](../HARDENING.md#the-s-checklist-every-step).

## Sources

- The Rust book, to panic or not to panic: https://doc.rust-lang.org/book/ch09-03-to-panic-or-not-to-panic.html
- std `thread::Builder`: https://doc.rust-lang.org/std/thread/struct.Builder.html
- std `Instant::checked_add`: https://doc.rust-lang.org/std/time/struct.Instant.html#method.checked_add
- std `usize::checked_div`: https://doc.rust-lang.org/std/primitive.usize.html#method.checked_div
- Clippy `indexing_slicing`, `arithmetic_side_effects`, `unwrap_used`, `expect_used`, `integer_division` (restriction): https://rust-lang.github.io/rust-clippy/master/index.html#indexing_slicing
- Found here: [pass 3](../ANTIPATTERNS.md#pass-3--2026-12-09), [pass 4](../ANTIPATTERNS.md#pass-4--2026-12-09), [pass 5](../ANTIPATTERNS.md#pass-5--2026-12-09), [pass 6](../ANTIPATTERNS.md#pass-6--2026-12-09), [pass 7](../ANTIPATTERNS.md#pass-7--2026-12-09), [pass 26](../ANTIPATTERNS.md#pass-26--2026-12-12)
