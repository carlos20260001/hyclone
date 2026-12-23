# Pair acquire and release with a guard; keep `Drop` infallible; don't `Clone` a unique resource

## Don't

```rust
let slot = workers.take();
run(call)?;             // an early return or a panic leaks the slot for good
workers.give(slot);

#[derive(Clone)]
struct PidFd(RawFd);    // two owners, two closes
```

## Do instead

```rust
pub struct Slot<'a> { workers: &'a Workers }
impl Drop for Slot<'_> {
    fn drop(&mut self) { self.workers.give_back() } // a counter update: cannot fail
}
let _slot = workers.take();  // given back on every path
run(call)?;

struct PidFd(OwnedFd);       // not Clone; share it through Arc<PidFd> if it must be shared
```

## Why

Hand-paired calls are skipped by every early return; a guard makes the
release structural. `Drop` cannot return an error, so work that can fail
or take long (unlinking files, syncing) belongs in an explicit method, or
the guard must be dropped where that cost is acceptable. Found here:
worker slots taken and given by hand, and `PidFd` not `Clone`
([pass 3](../ANTIPATTERNS.md#pass-3--2026-12-09)); the `Drop` impls checked ([pass 24](../ANTIPATTERNS.md#pass-24--2026-12-12)); a busy
flag cleared by a guard ([pass 30](../ANTIPATTERNS.md#pass-30--2026-12-14)); a wait object cleared by a
guard ([pass 35](../ANTIPATTERNS.md#pass-35--2026-12-21)).

## Sources

- Rust Design Patterns, RAII guards: https://rust-unofficial.github.io/patterns/patterns/behavioural/RAII.html
- std `Drop`: https://doc.rust-lang.org/std/ops/trait.Drop.html
- std `OwnedFd`: https://doc.rust-lang.org/std/os/fd/struct.OwnedFd.html
- Found here: [pass 3](../ANTIPATTERNS.md#pass-3--2026-12-09), [pass 24](../ANTIPATTERNS.md#pass-24--2026-12-12), [pass 30](../ANTIPATTERNS.md#pass-30--2026-12-14), [pass 35](../ANTIPATTERNS.md#pass-35--2026-12-21)
