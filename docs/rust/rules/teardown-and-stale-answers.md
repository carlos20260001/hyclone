# Teardown keeps what a waiter still needs; a stale answer never reaches a newer request

## Don't

```rust
fn remove(&mut self) {
    self.gone = true;
    self.request = None;          // drops an answer already given
}
fn interrupt(&mut self) {
    self.interrupted = true;      // hits whichever call runs next
}
```

## Do instead

```rust
fn remove(&mut self) {
    self.gone = true;
    if self.request.as_ref().is_some_and(|r| r.answer.is_none()) {
        self.request = None;      // withdraw only an unanswered request
    }
}
fn interrupt(&mut self, call: Ticket) {
    if self.current == Some(call) { self.interrupted = true; } // a stale ticket is dropped
}
// the waiter looks for its answer before it looks at `gone`
```

## Why

A woken waiter runs after the thread that woke it, and after anything that
happens in between: teardown must leave it what it was woken for, and a
reply, interruption or wake-up must name the request it belongs to.
Found here: loom found a reply lost when the thread was unregistered
before the requester ran ([pass 31](../ANTIPATTERNS.md#pass-31--2026-12-18)); interruptions carry tickets
([pass 35](../ANTIPATTERNS.md#pass-35--2026-12-21)); a push racing a close is delivered or dropped, never
left ([pass 32](../ANTIPATTERNS.md#pass-32--2026-12-19)). Still to apply: objects of a dead team
([Next categories](../ANTIPATTERNS.md#next-categories)).

## Sources

- std `Condvar` (a wake-up is only a hint; re-check the state): https://doc.rust-lang.org/std/sync/struct.Condvar.html#method.wait
- loom: https://docs.rs/loom/latest/loom/
- The Rust book, shared-state concurrency: https://doc.rust-lang.org/book/ch16-03-shared-state.html
- Found here: [pass 31](../ANTIPATTERNS.md#pass-31--2026-12-18), [pass 32](../ANTIPATTERNS.md#pass-32--2026-12-19), [pass 35](../ANTIPATTERNS.md#pass-35--2026-12-21)
