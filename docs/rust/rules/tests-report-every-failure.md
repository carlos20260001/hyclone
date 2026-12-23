# A failing test reports every mismatch, and only the difference

## Don't

```rust
for case in &cases {
    assert_eq!(rust(case), reference(case)); // stops at the first; the rest stay hidden
}
assert_eq!(dump, golden);                    // prints two 200-line texts in full
```

## Do instead

```rust
let bad: Vec<String> = cases.iter()
    .filter_map(|c| {
        let (got, want) = (rust(c), reference(c));
        (got != want).then(|| format!("{c:?}: got {got:?}, want {want:?}"))
    })
    .collect();
assert!(bad.is_empty(), "{} mismatches:\n{}", bad.len(), bad.join("\n"));

assert_same_lines(&dump, &golden); // first differing line, both versions, both counts
```

## Why

A test that stops at the first mismatch turns one run into many, and one
that prints two whole texts makes the reader find the difference by eye.
Collect all failures, then fail once; show where two outputs part. Where
stopping at the first failure is enough (a property checked per input),
keep the plain assert. Found here: the 400-case parity test
([pass 7](../ANTIPATTERNS.md#pass-7--2026-12-09)) and the reader's golden test ([pass 8](../ANTIPATTERNS.md#pass-8--2026-12-09)).

## Sources

- The Rust book, custom failure messages: https://doc.rust-lang.org/book/ch11-01-writing-tests.html#adding-custom-failure-messages
- Found here: [pass 7](../ANTIPATTERNS.md#pass-7--2026-12-09), [pass 8](../ANTIPATTERNS.md#pass-8--2026-12-09)
