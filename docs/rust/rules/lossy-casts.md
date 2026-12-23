# Convert integers with `TryFrom` or a named wrap; never a silent `as`

## Don't

```rust
let capacity = guest_arg as usize;   // a negative value becomes huge
let len = buf.len() as u32;          // truncates past 4 GiB
let id = raw as i32;                 // a wrap: meant or not? nobody can tell
let cap = self.capacity as usize;    // checked once, cast at every use
```

## Do instead

```rust
let capacity = usize::try_from(guest_arg).map_err(|_| B_BAD_VALUE)?;
let len = u32::try_from(buf.len())?;
let id = raw.cast_signed();          // the wrap is meant, and says so
struct Port { capacity: usize }      // store the checked type once
```

```toml
[workspace.lints.clippy]
cast_possible_truncation = "deny"
cast_sign_loss = "deny"
cast_possible_wrap = "deny"
```

## Why

`as` between integers truncates, wraps or changes sign without a word, and
on untrusted values that turns into wrong sizes and offsets. Clippy's three
cast lints are pedantic, so they must be enabled; once the code is clean,
make them a gate. Found here: unchecked `as` in the server ([pass 1](../ANTIPATTERNS.md#pass-1--2026-12-09-4b3b120)),
the pedantic scan ([pass 9](../ANTIPATTERNS.md#pass-9--2026-12-09)), the gate ([pass 10](../ANTIPATTERNS.md#pass-10--2026-12-09)), guest
ids compared with `cast_signed` ([pass 33](../ANTIPATTERNS.md#pass-33--2026-12-19)).

## Sources

- The Rust Reference, numeric casts: https://doc.rust-lang.org/reference/expressions/operator-expr.html#numeric-cast
- std `TryFrom`: https://doc.rust-lang.org/std/convert/trait.TryFrom.html
- std `u32::cast_signed`: https://doc.rust-lang.org/std/primitive.u32.html#method.cast_signed
- Clippy `cast_possible_truncation`, `cast_sign_loss`, `cast_possible_wrap` (pedantic): https://rust-lang.github.io/rust-clippy/master/index.html#cast_possible_truncation
- Found here: [pass 1](../ANTIPATTERNS.md#pass-1--2026-12-09-4b3b120), [pass 9](../ANTIPATTERNS.md#pass-9--2026-12-09), [pass 10](../ANTIPATTERNS.md#pass-10--2026-12-09), [pass 33](../ANTIPATTERNS.md#pass-33--2026-12-19)
