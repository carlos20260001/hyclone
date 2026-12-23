# Give each kind of id, and each domain of a value, its own newtype

## Don't

```rust
fn add_thread(&mut self, team: i32, id: i32);  // add_thread(tid, team) compiles
fn to_linux(errno: i32) -> i32;                // which side's errno?
```

## Do instead

```rust
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[repr(transparent)]
pub struct TeamId(i32);
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[repr(transparent)]
pub struct ThreadId(i32);

fn add_thread(&mut self, team: TeamId, id: ThreadId);
fn to_linux(errno: GuestErrno) -> LinuxErrno;
// wrap at the boundary (the kernel's pid, the wire word); unwrap only there
```

## Why

Two ids of one integer type can be swapped silently; a newtype costs
nothing at run time and turns the swap into a compile error. Converting
often shows bugs of its own. Found here: `TeamId` and `ThreadId`, and a
thread filed under two teams found while converting ([pass 27](../ANTIPATTERNS.md#pass-27--2026-12-12));
guest and host errno and flags ([pass 3](../ANTIPATTERNS.md#pass-3--2026-12-09)); port and semaphore ids
still `i32` ([Next categories](../ANTIPATTERNS.md#next-categories)).

## Sources

- API Guidelines, C-NEWTYPE: https://rust-lang.github.io/api-guidelines/type-safety.html#c-newtype
- Rust Design Patterns, newtype: https://rust-unofficial.github.io/patterns/patterns/behavioural/newtype.html
- The Rust Reference, `repr(transparent)`: https://doc.rust-lang.org/reference/type-layout.html#the-transparent-representation
- Found here: [pass 3](../ANTIPATTERNS.md#pass-3--2026-12-09), [pass 27](../ANTIPATTERNS.md#pass-27--2026-12-12)
