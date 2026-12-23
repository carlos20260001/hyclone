# Move or borrow data instead of copying it

## Don't

```rust
fn entries(tree: &Tree) -> Vec<Entry> {
    tree.nodes.iter()
        .map(|n| Entry { name: n.name.clone(), data: n.data.clone() })
        .collect()                    // the tree is dropped right after
}
fn read_raw(&self) -> Vec<u8> { self.inline.to_vec() } // copies inline data
let dead: Vec<Pid> = table.keys().copied().filter(is_dead).collect();
for pid in dead { table.remove(&pid); }                 // collect, then loop again
```

## Do instead

```rust
fn entries(tree: Tree) -> Vec<Entry> {          // consume: bytes move
    tree.nodes.into_iter().map(|n| Entry { name: n.name, data: n.data }).collect()
}
fn read_raw(&self) -> Cow<'_, [u8]> { Cow::Borrowed(&self.inline) } // owned only when decoded
table.retain(|pid, _| !is_dead(pid));           // one pass
```

## Why

A clone made to satisfy the borrow checker hides an ownership question and
costs a copy; it is a documented anti-pattern, though acceptable in a
prototype. Clippy's `redundant_clone` and `needless_collect` are nursery
lints, off by default, so this needs reading, not only a gate.
`Arc::clone(&x)` versus `x.clone()` is style. Found here: the package
reader copied every name and datum out of a temporary tree and returned
copies of inline data ([pass 1](../ANTIPATTERNS.md#pass-1--2026-12-09-4b3b120)); dead entries were collected and
removed in a second loop ([pass 5](../ANTIPATTERNS.md#pass-5--2026-12-09)).

## Sources

- Rust Design Patterns, clone to satisfy the borrow checker: https://rust-unofficial.github.io/patterns/anti_patterns/borrow_clone.html
- The Rust book, the trade-offs of using `clone`: https://doc.rust-lang.org/book/ch12-03-improving-error-handling-and-modularity.html#the-trade-offs-of-using-clone
- std `Cow`: https://doc.rust-lang.org/std/borrow/enum.Cow.html
- std `HashMap::retain`: https://doc.rust-lang.org/std/collections/struct.HashMap.html#method.retain
- Clippy `redundant_clone`, `needless_collect` (nursery): https://rust-lang.github.io/rust-clippy/master/index.html#redundant_clone
- Found here: [pass 1](../ANTIPATTERNS.md#pass-1--2026-12-09-4b3b120), [pass 5](../ANTIPATTERNS.md#pass-5--2026-12-09)
