# Test past the smallest case and through the whole path, and see each test fail

## Don't

```rust
#[test]
fn reads_a_package() {
    let pkg = build_package(&[entry("a", b"x")]); // one entry, one chunk, one thread
    assert!(read(&pkg).is_ok());                  // written after the fix, never seen failing
}
```

## Do instead

```rust
#[test]
fn reads_a_package_of_three_chunks() {
    let pkg = build_package(&[entry("a", &[7; 3 * CHUNK])]); // crosses the boundaries
    assert_eq!(read(&pkg).unwrap().data("a"), [7; 3 * CHUNK]);
}
// run it on the old code (a worktree) and watch it fail; for a compile-time
// check, mutate a constant and watch the build fail; for a loom model, put
// the old shape back and watch it deadlock
// drive the real binary the way production starts it (tests/activation.rs)
// write the hostile tests' inputs out as fuzz seeds
```

## Why

Bugs live at boundaries the smallest case never reaches, and behaviour
tested only in pieces can fail when the pieces meet. A test that has never
failed may test nothing. Found here: a bug hidden behind one-chunk test
packages ([pass 17](../ANTIPATTERNS.md#pass-17--2026-12-11)); socket activation end to end
([pass 25](../ANTIPATTERNS.md#pass-25--2026-12-12)); fuzz seeds from the tests ([pass 24](../ANTIPATTERNS.md#pass-24--2026-12-12));
mutation checks ([pass 20](../ANTIPATTERNS.md#pass-20--2026-12-11), [pass 21](../ANTIPATTERNS.md#pass-21--2026-12-11)); models shown to
fail ([pass 31](../ANTIPATTERNS.md#pass-31--2026-12-18)); more such tests listed in
[Next categories](../ANTIPATTERNS.md#next-categories).

## Sources

- The Rust book, integration tests: https://doc.rust-lang.org/book/ch11-03-test-organization.html#integration-tests
- Rust Fuzz Book, cargo-fuzz: https://rust-fuzz.github.io/book/cargo-fuzz.html
- loom: https://docs.rs/loom/latest/loom/
- Found here: [pass 17](../ANTIPATTERNS.md#pass-17--2026-12-11), [pass 20](../ANTIPATTERNS.md#pass-20--2026-12-11), [pass 24](../ANTIPATTERNS.md#pass-24--2026-12-12), [pass 25](../ANTIPATTERNS.md#pass-25--2026-12-12), [pass 31](../ANTIPATTERNS.md#pass-31--2026-12-18)
