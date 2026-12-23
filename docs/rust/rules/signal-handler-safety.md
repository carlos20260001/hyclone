# In a signal handler, use only async-signal-safe calls and atomics

## Don't

```rust
extern "C" fn on_signal(_: c_int) {
    eprintln!("interrupted");                   // locks stderr, may allocate
    lock(&STATE).interrupted = true;            // deadlocks if this thread held it
}
```

## Do instead

```rust
static INTERRUPTED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: c_int) {
    INTERRUPTED.store(true, Ordering::Release); // the only work: an atomic store
}
// A warning printed once per call site: an atomic exchange on a static flag,
// then a raw write(2) of a fixed message; no lock, no allocation.
```

## Why

A handler interrupts arbitrary code, possibly inside the allocator or while
the same thread holds the lock the handler wants. Only the functions listed
as async-signal-safe, and lock-free atomics, may run there; everything else
is deferred to normal code that reads the flag. Found here: the guest's
once-only diagnostics ([pass 34](../ANTIPATTERNS.md#pass-34--2026-12-21)) and the loader's interrupt and
kill paths ([pass 35](../ANTIPATTERNS.md#pass-35--2026-12-21)), both in code that runs in signal handlers.

## Sources

- signal-safety(7): https://man7.org/linux/man-pages/man7/signal-safety.7.html
- std atomics: https://doc.rust-lang.org/std/sync/atomic/index.html
- Found here: [pass 34](../ANTIPATTERNS.md#pass-34--2026-12-21), [pass 35](../ANTIPATTERNS.md#pass-35--2026-12-21)
