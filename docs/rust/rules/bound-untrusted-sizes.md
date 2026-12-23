# Bound every size, count, depth and per-client total from untrusted input

## Don't

```rust
let mut chunks = Vec::with_capacity(header.chunk_count); // the header's claim
let maps = fs::read_to_string(format!("/proc/{pid}/maps"))?; // its owner decides the size
fn walk(node: &Node) { for c in &node.children { walk(c) } } // depth chosen by the file
static TOTAL: AtomicUsize = AtomicUsize::new(0);         // one global cap for all clients
```

## Do instead

```rust
check_table_fits(&header, stored_bytes)?;    // bound the count by bytes really present
let mut chunks = Vec::new();
chunks.try_reserve(header.chunk_count)?;
let lines = BufReader::new(file.take(MAX_BYTES)).lines().take(MAX_LINES);
fn walk(node: &Node, depth: usize) -> Result<()> {
    if depth > MAX_DEPTH { return Err(TooDeep) }
    node.children.iter().try_for_each(|c| walk(c, depth + 1))
}
// limits per client as well as in total, so one client cannot deny the rest
```

## Why

A reservation sized by a claim aborts the process before any check can
run; a global cap lets one client starve the others. Keep the default
`HashMap` hasher (seeded SipHash) where clients choose the keys. Found
here: a package of a few hundred bytes made the reader reserve about
100 GB ([pass 2](../ANTIPATTERNS.md#pass-2--2026-12-09)); `/proc/<pid>/maps` read whole
([pass 29](../ANTIPATTERNS.md#pass-29--2026-12-13)); limits for copies, listings and entries
([pass 30](../ANTIPATTERNS.md#pass-30--2026-12-14)); a count bounded before allocating ([pass 35](../ANTIPATTERNS.md#pass-35--2026-12-21));
global caps ([O6](../ANTIPATTERNS.md#open-findings)); hash keys ([pass 23](../ANTIPATTERNS.md#pass-23--2026-12-12)).

## Sources

- std `Vec::try_reserve`: https://doc.rust-lang.org/std/vec/struct.Vec.html#method.try_reserve
- std `Read::take`: https://doc.rust-lang.org/std/io/trait.Read.html#method.take
- std `HashMap` (HashDoS resistance): https://doc.rust-lang.org/std/collections/struct.HashMap.html
- [HARDENING.md](../HARDENING.md#the-s-checklist-every-step), "Bounds before allocation" and "Totals"
- Found here: [pass 2](../ANTIPATTERNS.md#pass-2--2026-12-09), [pass 23](../ANTIPATTERNS.md#pass-23--2026-12-12), [pass 29](../ANTIPATTERNS.md#pass-29--2026-12-13), [pass 30](../ANTIPATTERNS.md#pass-30--2026-12-14), [pass 35](../ANTIPATTERNS.md#pass-35--2026-12-21), [Open findings](../ANTIPATTERNS.md#open-findings) O6
