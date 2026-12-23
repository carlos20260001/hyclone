# Never hold a lock across a wait, blocking I/O or a second kind of resource

## Don't

Wait for a worker slot (or a socket, another process, a peer's memory)
with a state lock held. (`lock(&m)` stands for taking a mutex with the
project's poison handling; the waits' poison handling is elided too.)

```rust
let given = workers.give(slot);            // give the slot back to wait
let mut st = sem.cond.wait_while(lock(&sem.state), |s| s.count == 0);
let slot = given.take_back();              // waits for a slot *holding the lock*
st.count -= 1;
```

## Do instead

```rust
let given = workers.give(slot);
{
    let st = lock(&sem.state);
    let _st = sem.cond.wait_while(st, |s| s.count == 0); // released inside the wait
}                                          // and dropped here
let slot = given.take_back();              // retaken with no lock held
let mut st = lock(&sem.state);             // lock anew and check again, in a loop
```

## Why

A lock and a slot (or any two resources) taken in opposite orders deadlock
just like two mutexes: here the woken waiter holds the lock and waits for
the slot, while the slot's holder waits for the lock. The same applies to
async code: no `std::sync::Mutex` guard across `.await` (Clippy
`await_holding_lock`, suspicious); `significant_drop_tightening` (nursery)
finds guards kept longer than needed. Found here: a deadlock with one
worker slot ([pass 15](../ANTIPATTERNS.md#pass-15--2026-12-09)), the independent audit ([pass 16](../ANTIPATTERNS.md#pass-16--2026-12-10)),
proved for every interleaving within loom's bound ([pass 31](../ANTIPATTERNS.md#pass-31--2026-12-18)),
kept in later ports ([pass 32](../ANTIPATTERNS.md#pass-32--2026-12-19), [pass 35](../ANTIPATTERNS.md#pass-35--2026-12-21)); the D
checklist's "No lock across a wait" in [HARDENING.md](../HARDENING.md#the-d-checklist-every-step).

## Sources

- std `Condvar::wait_while`: https://doc.rust-lang.org/std/sync/struct.Condvar.html#method.wait_while
- std `Mutex`: https://doc.rust-lang.org/std/sync/struct.Mutex.html
- Tokio tutorial, holding a MutexGuard across an `.await`: https://tokio.rs/tokio/tutorial/shared-state#holding-a-mutexguard-across-an-await
- Clippy `await_holding_lock` (suspicious), `significant_drop_tightening` (nursery): https://rust-lang.github.io/rust-clippy/master/index.html#await_holding_lock
- loom: https://docs.rs/loom/latest/loom/
- Found here: [pass 15](../ANTIPATTERNS.md#pass-15--2026-12-09), [pass 16](../ANTIPATTERNS.md#pass-16--2026-12-10), [pass 31](../ANTIPATTERNS.md#pass-31--2026-12-18), [pass 35](../ANTIPATTERNS.md#pass-35--2026-12-21)
