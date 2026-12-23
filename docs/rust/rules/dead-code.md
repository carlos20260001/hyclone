# Delete code, exports and dependencies nobody uses, first those holding `unsafe`

## Don't

```rust
pub fn open_log(&self) -> io::Result<File> { sys::create_file(&self.dir, LOG) } // no caller
pub const MAX_QUEUE_LENGTH: usize = 4096;   // pub in a private module, re-exported nowhere
let _ = self.unused_field;                  // silences the warning, keeps the field
```

## Do instead

```rust
// open_log, LOG and sys::create_file removed: one unsafe block fewer to audit
pub(crate) const MAX_QUEUE_LENGTH: usize = 4096;
```

```toml
[workspace.lints.rust]
unreachable_pub = "warn"
unused_crate_dependencies = "warn"
```

## Why

Unused code still has to be read, audited and kept compiling; when it
holds an `unsafe` block, it keeps an obligation alive for nothing. A
needless `pub` hides dead items from the compiler's `dead_code` lint, and
an unused dependency is supply-chain surface. Found here: the removed log
helper and its `unsafe` ([pass 28](../ANTIPATTERNS.md#pass-28--2026-12-12)), a needless `pub`
([pass 19](../ANTIPATTERNS.md#pass-19--2026-12-11)), declared dependencies checked ([pass 22](../ANTIPATTERNS.md#pass-22--2026-12-11)),
a field silenced with `let _ =` ([pass 1](../ANTIPATTERNS.md#pass-1--2026-12-09-4b3b120)).

## Sources

- rustc lint `dead_code`: https://doc.rust-lang.org/rustc/lints/listing/warn-by-default.html#dead-code
- rustc lints `unreachable_pub`, `unused_crate_dependencies`: https://doc.rust-lang.org/rustc/lints/listing/allowed-by-default.html#unreachable-pub
- Found here: [pass 1](../ANTIPATTERNS.md#pass-1--2026-12-09-4b3b120), [pass 19](../ANTIPATTERNS.md#pass-19--2026-12-11), [pass 22](../ANTIPATTERNS.md#pass-22--2026-12-11), [pass 28](../ANTIPATTERNS.md#pass-28--2026-12-12)
