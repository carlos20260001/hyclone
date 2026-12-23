# Make a clean lint a gate; give every exemption a reason, and prefer `#[expect]`

## Don't

```rust
#![deny(warnings)]                              // in the source: a new toolchain breaks the build
#[allow(clippy::cast_possible_truncation)]      // why? still needed?
const INT_LEN: socklen_t = size_of::<c_int>() as socklen_t;
```

## Do instead

```toml
[workspace.lints.clippy]
cast_possible_truncation = "deny"
allow_attributes_without_reason = "deny"
```

```rust
const _: () = assert!(size_of::<c_int>() < 1 << 16);
#[expect(clippy::cast_possible_truncation, reason = "the assert above bounds it")]
const INT_LEN: socklen_t = size_of::<c_int>() as socklen_t;
// CI: cargo clippy --workspace --all-targets --keep-going -- -D warnings
```

## Why

A scan that is clean today drifts unless it fails the build; an exemption
without a reason cannot be reviewed, and `#[expect]` fails once it is no
longer needed, where `#[allow]` stays for ever. Keep `-D warnings` in CI,
not `#![deny(warnings)]` in the source, and use `--keep-going` so one
crate's failure does not hide the next crate's warnings. Use `allow` only
where the lint may or may not fire (generated code). Found here: the cast
gate ([pass 10](../ANTIPATTERNS.md#pass-10--2026-12-09)), reasons and `--keep-going` ([pass 11](../ANTIPATTERNS.md#pass-11--2026-12-09)),
`#[expect]` ([pass 12](../ANTIPATTERNS.md#pass-12--2026-12-09)), lints already gated ([pass 8](../ANTIPATTERNS.md#pass-8--2026-12-09)).

## Sources

- The Rust Reference, lint reasons and `#[expect]`: https://doc.rust-lang.org/reference/attributes/diagnostics.html#lint-reasons
- Clippy `allow_attributes_without_reason`, `allow_attributes` (restriction): https://rust-lang.github.io/rust-clippy/master/index.html#allow_attributes_without_reason
- Rust Design Patterns, `#![deny(warnings)]`: https://rust-unofficial.github.io/patterns/anti_patterns/deny-warnings.html
- Found here: [pass 8](../ANTIPATTERNS.md#pass-8--2026-12-09), [pass 10](../ANTIPATTERNS.md#pass-10--2026-12-09), [pass 11](../ANTIPATTERNS.md#pass-11--2026-12-09), [pass 12](../ANTIPATTERNS.md#pass-12--2026-12-09)
