# A comment that states behaviour must be true; check it against the code or the system

## Don't

```rust
/// Safe to drop under the teams lock.        (it now unlinks large files)
pub struct Orphans { files: Vec<PathBuf> }

// SAFETY: a foreign tid only makes the call fail.   (a same-user tid succeeds)
let rc = unsafe { libc::sched_setscheduler(tid, policy, &param) };
```

## Do instead

```rust
/// Unlinks the files when dropped, which can take long: drop it after
/// releasing the teams lock.
pub struct Orphans { files: Vec<PathBuf> }

// SAFETY: `param` is a valid `sched_param` for the call. Any thread of this
// user is accepted; the caller has checked that `tid` is the caller's own.
let rc = unsafe { libc::sched_setscheduler(tid, policy, &param) };
```

Where a claim can be a test, a doc test or an assertion, make it one.

## Why

Comments are believed, not compiled: a false SAFETY note or a wrong claim
about the system misleads every later reviewer, and README text about a
harness can promise coverage the code does not give. Found here: claims
about the system checked against its sources found a real bug
([pass 17](../ANTIPATTERNS.md#pass-17--2026-12-11)); a fuzz target fed less than its README said
([pass 12](../ANTIPATTERNS.md#pass-12--2026-12-09)); a stale `Drop` note and SAFETY comment
([pass 29](../ANTIPATTERNS.md#pass-29--2026-12-13)).

## Sources

- API Guidelines, C-FAILURE (document errors, panics and safety): https://rust-lang.github.io/api-guidelines/documentation.html#c-failure
- rustdoc, documentation tests: https://doc.rust-lang.org/rustdoc/write-documentation/documentation-tests.html
- Clippy `missing_panics_doc`, `missing_errors_doc` (pedantic): https://rust-lang.github.io/rust-clippy/master/index.html#missing_panics_doc
- Found here: [pass 12](../ANTIPATTERNS.md#pass-12--2026-12-09), [pass 17](../ANTIPATTERNS.md#pass-17--2026-12-11), [pass 29](../ANTIPATTERNS.md#pass-29--2026-12-13)
