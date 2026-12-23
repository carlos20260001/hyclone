# Choose the shared-state type that fits; break cycles with `Weak`

## Don't

```rust
let state = Arc::new(RefCell::new(s));   // Arc does not make RefCell Sync
let flag = Arc::new(Mutex::new(false));  // a lock around one bool
let name: Arc<String> = Arc::new(text);  // two indirections
struct Node { parent: Rc<RefCell<Node>>, children: Vec<Rc<RefCell<Node>>> } // a cycle: never freed
let table = parent_table.clone();        // copies 16 MiB on every fork
```

## Do instead

```rust
let state = Arc::new(Mutex::new(s));
let flag = Arc::new(AtomicBool::new(false)); // keep a Mutex if a Condvar waits on it
let name: Arc<str> = Arc::from(text);
struct Node { parent: Weak<RefCell<Node>>, children: Vec<Rc<RefCell<Node>>> }
let table: Arc<IdTable<Image>> = Arc::clone(&parent_table); // shared until written
Arc::make_mut(&mut table).insert(id, image);                 // copies only if shared
```

In async code keep critical sections short, shard a hot lock, or give the
state to one task that receives messages; never hold a `std::sync::Mutex`
guard across `.await`.

## Why

`Arc` shares ownership; it does not make the data inside thread-safe, and
`Rc`/`Arc` cycles leak. Clippy flags the common mistakes:
`arc_with_non_send_sync` (suspicious), `redundant_allocation` (perf:
`Arc<Rc<T>>`, `Rc<Arc<T>>`, `Arc<&T>`, `Rc<Box<T>>`), `rc_mutex`, `rc_buffer`,
`mutex_atomic`, `mutex_integer` (restriction; the last two misfire when the
mutex pairs with a `Condvar`). Found here: [O7](../ANTIPATTERNS.md#open-findings) (a fork copies the
image table; plan: `Arc::make_mut`); a `busy` `AtomicBool` with a guard
replaced a mutex held across extraction ([pass 30](../ANTIPATTERNS.md#pass-30--2026-12-14)); `Relaxed` only
where uniqueness, not order, is needed ([pass 3](../ANTIPATTERNS.md#pass-3--2026-12-09)).

## Sources

- std `Arc` (`make_mut`, `get_mut`): https://doc.rust-lang.org/std/sync/struct.Arc.html#method.make_mut
- The Rust book, reference cycles: https://doc.rust-lang.org/book/ch15-06-reference-cycles.html
- The Rust book, interior mutability: https://doc.rust-lang.org/book/ch15-05-interior-mutability.html
- std atomics: https://doc.rust-lang.org/std/sync/atomic/index.html
- Tokio tutorial, shared state: https://tokio.rs/tokio/tutorial/shared-state
- Clippy lints: https://rust-lang.github.io/rust-clippy/master/index.html#arc_with_non_send_sync, #redundant_allocation, #rc_mutex, #rc_buffer, #mutex_atomic, #mutex_integer
- Found here: [Open findings](../ANTIPATTERNS.md#open-findings) O7, [pass 3](../ANTIPATTERNS.md#pass-3--2026-12-09), [pass 30](../ANTIPATTERNS.md#pass-30--2026-12-14)
