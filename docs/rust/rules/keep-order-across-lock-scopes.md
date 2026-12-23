# When one operation is split across lock scopes, keep its steps in order

## Don't

Move work out of a critical section (to keep I/O outside the lock) and let
a step that publishes the result run before the work it announces:

```rust
let child = {
    let mut teams = lock(&self.teams);
    teams.fork(parent)          // also lets the child run
};
copy_shared_files(&parent, &child); // the child may already be reading them
```

## Do instead

```rust
let child = {
    let mut teams = lock(&self.teams);
    teams.fork_locked(parent)   // the child stays held
};
copy_shared_files(&parent, &child);
child.unlock();                 // published last, as in the original
```

## Why

Between two lock scopes other threads see the state as it is; a step
moved from one scope to another changes what they can observe. When
splitting, list the original's order of observable effects and check that
each moved step still comes after what it depends on. Found here: `fork`
released the child before its shared files were copied ([pass 29](../ANTIPATTERNS.md#pass-29--2026-12-13));
events collected under the teams lock are delivered after it, in the
original order ([pass 32](../ANTIPATTERNS.md#pass-32--2026-12-19)).

## Sources

- std `Mutex` (guards and scopes): https://doc.rust-lang.org/std/sync/struct.Mutex.html
- The Rust book, shared-state concurrency: https://doc.rust-lang.org/book/ch16-03-shared-state.html
- loom, to check the interleavings: https://docs.rs/loom/latest/loom/
- Found here: [pass 29](../ANTIPATTERNS.md#pass-29--2026-12-13), [pass 32](../ANTIPATTERNS.md#pass-32--2026-12-19)
