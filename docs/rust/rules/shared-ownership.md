# Design ownership first; share only what is really shared

## Don't

Reach for shared ownership to make the borrow checker quiet, or pass every
dependency as an `Arc`:

```rust
struct Server { teams: Arc<Mutex<Teams>>, config: Arc<Config> }

fn handle(server: &Server) {
    let teams = Arc::clone(&server.teams); // only to end a borrow early
    worker(teams, Arc::clone(&server.config));
}
```

## Do instead

Pick the first rung that fits: `T` (one owner); `&T` / `&mut T` (temporary
access); move `T` (transfer); `Arc<T>` (shared and immutable across threads,
`T: Send + Sync`); `Arc<Mutex<T>>` or `Arc<RwLock<T>>` (shared and mutable
across threads); atomics instead of a mutex around one integer or bool;
`Rc<T>` and `Rc<RefCell<T>>` for the same in one thread. `Option<T>` means a
value that may be absent, not "optional ownership".

```rust
fn handle(teams: &mut Teams, config: &Config) { /* borrow for the call */ }

std::thread::scope(|s| {
    s.spawn(|| scan(&table)); // borrows across threads, no Arc
});
```

## Why

`Arc` is not an antipattern in itself (guidance, not a rule of the
language): the smell is shared ownership standing in for an ownership
design, which leaves unclear who frees what and lets cycles keep objects
alive. Found here: the first review kept every `Mutex` because each guards
state threads really share ([pass 1](../ANTIPATTERNS.md#pass-1--2026-12-09-4b3b120)); a C++ `shared_ptr` tree with
`weak_ptr` parents became an owned tree ([pass 30](../ANTIPATTERNS.md#pass-30--2026-12-14)); listeners
became records owned by their registries ([pass 32](../ANTIPATTERNS.md#pass-32--2026-12-19)).

## Sources

- std `Arc`: https://doc.rust-lang.org/std/sync/struct.Arc.html
- The Rust book, shared-state concurrency: https://doc.rust-lang.org/book/ch16-03-shared-state.html
- `std::thread::scope`: https://doc.rust-lang.org/std/thread/fn.scope.html
- API Guidelines, C-CALLER-CONTROL: https://rust-lang.github.io/api-guidelines/flexibility.html#c-caller-control
- Rust Design Patterns, clone to satisfy the borrow checker: https://rust-unofficial.github.io/patterns/anti_patterns/borrow_clone.html
- Found here: [pass 1](../ANTIPATTERNS.md#pass-1--2026-12-09-4b3b120), [pass 30](../ANTIPATTERNS.md#pass-30--2026-12-14), [pass 32](../ANTIPATTERNS.md#pass-32--2026-12-19), [pass 35](../ANTIPATTERNS.md#pass-35--2026-12-21)
