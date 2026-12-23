# Parse in pure functions, apart from the I/O that feeds them, and test them with hostile input

## Don't

```rust
fn parent(pid: u32) -> io::Result<u32> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat"))?;
    let fields: Vec<&str> = stat.split(' ').collect(); // a name with spaces moves them
    Ok(fields[3].parse().unwrap_or(0))                 // and nothing can test this
}
```

## Do instead

```rust
fn parent(pid: u32) -> io::Result<Option<u32>> {
    Ok(parent_from_stat(&fs::read_to_string(format!("/proc/{pid}/stat"))?))
}

/// `pid (name) state ppid …`; the name is chosen by the process and may hold `)`.
fn parent_from_stat(stat: &str) -> Option<u32> {
    let (_, rest) = stat.rsplit_once(')')?;
    rest.split_ascii_whitespace().nth(1)?.parse().ok()
}

#[test]
fn a_name_shaped_like_fields_does_not_move_them() {
    assert_eq!(parent_from_stat("9 (x) S 1 ) S 7 9 9"), Some(7));
}
```

## Why

A parser fused with the read that feeds it can only be tested on whatever
the machine happens to hold, so the hostile cases never run; a pure
function takes them as plain strings, and can be fuzzed. Found here: the
`/proc` readers that decide whether a process is the caller's child
([pass 13](../ANTIPATTERNS.md#pass-13--2026-12-09)).

## Sources

- The Rust book, separation of concerns: https://doc.rust-lang.org/book/ch12-03-improving-error-handling-and-modularity.html#separation-of-concerns-for-binary-projects
- The Rust book, writing tests: https://doc.rust-lang.org/book/ch11-01-writing-tests.html
- Rust Fuzz Book, cargo-fuzz: https://rust-fuzz.github.io/book/cargo-fuzz.html
- Found here: [pass 13](../ANTIPATTERNS.md#pass-13--2026-12-09)
