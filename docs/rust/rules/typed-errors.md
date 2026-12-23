# Return typed errors that keep their source; mark public error enums `#[non_exhaustive]`

## Don't

```rust
pub enum ServerError { Runtime(String) }

Err(ServerError::Runtime(format!("cannot open {path:?}: {e}"))) // source lost
```

## Do instead

```rust
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ServerError {
    #[error("cannot {action} {path:?}")]
    Io { action: &'static str, path: PathBuf, #[source] source: io::Error },
    #[error("refusing {path:?}: {reason}")]
    Refused { path: PathBuf, reason: Refusal },
}
```

## Why

A string error cannot be matched: a caller (or a test) cannot tell a
security refusal from an I/O failure, and the underlying error is gone
from the `source()` chain. `#[non_exhaustive]` lets the crate add a kind
of failure without breaking callers. Found here: status codes turned into
`Result` ([pass 2](../ANTIPATTERNS.md#pass-2--2026-12-09)), parts and limits in the reader's error
([pass 3](../ANTIPATTERNS.md#pass-3--2026-12-09)), `ServerError::Runtime(String)` ([pass 6](../ANTIPATTERNS.md#pass-6--2026-12-09)).

## Sources

- API Guidelines, C-GOOD-ERR: https://rust-lang.github.io/api-guidelines/interoperability.html#c-good-err
- std `Error::source`: https://doc.rust-lang.org/std/error/trait.Error.html#method.source
- The Rust Reference, `non_exhaustive`: https://doc.rust-lang.org/reference/attributes/type_system.html#the-non_exhaustive-attribute
- thiserror: https://docs.rs/thiserror/latest/thiserror/
- Found here: [pass 2](../ANTIPATTERNS.md#pass-2--2026-12-09), [pass 3](../ANTIPATTERNS.md#pass-3--2026-12-09), [pass 6](../ANTIPATTERNS.md#pass-6--2026-12-09)
