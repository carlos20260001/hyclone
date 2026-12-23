# Use the standard library's function instead of writing it again

## Don't

```rust
if line.starts_with("PPid:") { let value = &line[5..]; }
let mut end = max;
while !name.is_char_boundary(end) { end -= 1; }
let (head, tail) = (&bytes[..8], &bytes[8..]);   // repeated by hand for each word
```

## Do instead

```rust
if let Some(value) = line.strip_prefix("PPid:") { }
let short = &name[..name.floor_char_boundary(max)];
let (words, rest) = bytes.as_chunks::<8>();      // fixed-size words, no index
let (_, after_name) = stat.rsplit_once(')')?;    // split at the last ')'
```

## Why

A hand-written version repeats a length or an index the library already
gets right, and each copy is a place for an off-by-one or a panic. Clippy's
`manual_strip` (complexity) catches the first case. Found here:
`strip_prefix` and `floor_char_boundary` ([pass 4](../ANTIPATTERNS.md#pass-4--2026-12-09)), `rsplit_once`
([pass 13](../ANTIPATTERNS.md#pass-13--2026-12-09)), `HashMap::retain` ([pass 5](../ANTIPATTERNS.md#pass-5--2026-12-09)), `as_chunks`
([pass 35](../ANTIPATTERNS.md#pass-35--2026-12-21)).

## Sources

- std `str::strip_prefix`: https://doc.rust-lang.org/std/primitive.str.html#method.strip_prefix
- std `str::floor_char_boundary`: https://doc.rust-lang.org/std/primitive.str.html#method.floor_char_boundary
- std `slice::as_chunks`: https://doc.rust-lang.org/std/primitive.slice.html#method.as_chunks
- Clippy `manual_strip` (complexity): https://rust-lang.github.io/rust-clippy/master/index.html#manual_strip
- Found here: [pass 4](../ANTIPATTERNS.md#pass-4--2026-12-09), [pass 5](../ANTIPATTERNS.md#pass-5--2026-12-09), [pass 13](../ANTIPATTERNS.md#pass-13--2026-12-09), [pass 35](../ANTIPATTERNS.md#pass-35--2026-12-21)
