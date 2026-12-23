# Keep fields private when they hold an invariant, above all behind `&mut`

## Don't

```rust
pub struct Thread { pub id: ThreadId, pub team: TeamId, pub name: String }

let t = teams.thread_mut(tid)?;
t.team = other; // filed under one team, now claims another
```

## Do instead

```rust
pub struct Thread { id: ThreadId, team: TeamId, pub name: String }

impl Thread {
    pub fn new(id: ThreadId, team: TeamId, name: String) -> Self { Self { id, team, name } }
    pub fn id(&self) -> ThreadId { self.id }
    pub fn team(&self) -> TeamId { self.team }
}
```

## Why

A container that files a value under a key relies on the key fields never
changing; a public field lets any holder of `&mut` break that, and the
container cannot notice. Fields that may change freely can stay public;
plain reports (info structs) can too. Found here: `Thread::{id, team}`
([pass 5](../ANTIPATTERNS.md#pass-5--2026-12-09)), `Team::{id, threads, incarnation}` ([pass 29](../ANTIPATTERNS.md#pass-29--2026-12-13));
`IdTable` hands out no `&mut` ([pass 6](../ANTIPATTERNS.md#pass-6--2026-12-09)); other containers still to
check ([Next categories](../ANTIPATTERNS.md#next-categories)).

## Sources

- API Guidelines, C-STRUCT-PRIVATE: https://rust-lang.github.io/api-guidelines/future-proofing.html#c-struct-private
- The Rust book, encapsulation: https://doc.rust-lang.org/book/ch18-01-what-is-oo.html#encapsulation-that-hides-implementation-details
- Found here: [pass 5](../ANTIPATTERNS.md#pass-5--2026-12-09), [pass 6](../ANTIPATTERNS.md#pass-6--2026-12-09), [pass 29](../ANTIPATTERNS.md#pass-29--2026-12-13)
