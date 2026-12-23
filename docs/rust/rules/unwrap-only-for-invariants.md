# `unwrap` and `expect` only for invariants; handle or propagate expected failure

## Don't

```rust
let text = std::fs::read_to_string(path).unwrap();       // missing file: panic
let url = cfg.db.as_ref().unwrap()
    .conn.as_ref().unwrap()
    .url.as_ref().unwrap();                               // which one was None?
let n: u16 = arg.parse().map_err(|e| format!("{e}"))?;    // source error lost in a String
let cfg = load_config().unwrap_or_default();              // corrupt file silently ignored
let cfg = match load_config() {
    Ok(c) => c,
    Err(e) => { eprintln!("{e}"); return Err(e); }        // logged here and again by the caller
};
let x = cache.get(k).unwrap_or(expensive());              // runs every time, hit or miss
let r = load().expect("failed");                          // `unwrap` with a different message
```

## Do instead

```rust
let text = std::fs::read_to_string(path)?;                // or .map_err(|e| Error::Read { path, source: e })?
let url = cfg.db.as_ref()
    .and_then(|db| db.conn.as_ref())
    .and_then(|c| c.url.as_ref())
    .ok_or(Error::MissingUrl)?;                           // a typed error, not a bare &str
let n: u16 = arg.parse().map_err(|source| Error::Port { source })?;
let cfg = match load_config() {
    Ok(c) => c,
    Err(e) if e.is_not_found() => Config::default(),      // the one failure that means "use defaults"
    Err(e) => return Err(e),                              // propagate; the top level reports it once
};
let x = cache.get(k).unwrap_or_else(expensive);
const ONE: NonZeroU32 = NonZeroU32::MIN;                  // checked at compile time, nothing to unwrap
let slot = table.get(i).expect("index comes from table.position, so it is in range");
```

## Why

Return `Result` or `Option` when the failure is expected: input, files,
the network, the system refusing a resource. Panic only when a bug has
broken an invariant. With `panic = "abort"`, a panic ends the process
([no-panic-on-untrusted-input](no-panic-on-untrusted-input.md)).

- **`expect` is still a panic.** Writing `expect` instead of `unwrap` does
  not handle anything. Use it where failure would be a bug, and write the
  message as the precondition that must hold, in the std "expect as
  precondition" style (the message should say why it cannot fail), not
  "failed". A production `unwrap` or `expect` must have that invariant
  written next to it. Otherwise, handle the failure or propagate it.
- **Handle the error or propagate it, never both.** If code logs an error
  and then returns it, the caller may report it a second time. Library
  code returns the error and lets the caller report it; it doesn't
  `eprintln!` it.
- **Keep the source error.** A `format!` into a `String` throws away the
  error's type and its `source()` chain. A typed error keeps them
  ([typed-errors](typed-errors.md)).
- **A `&str` with `?` limits the return type.** `ok_or("…")?` compiles only
  when the function returns an error type that `&str` converts into, such
  as `&str`, `String` or `Box<dyn Error>`. It doesn't compile when the
  function returns `io::Error` or `anyhow::Error`.
- **A silent default hides failures.** `unwrap_or_default` discards the
  `Err` value, so a corrupt file or a permission error becomes an empty
  config. Default only on the one failure that means "absent".
- **`unwrap_or` evaluates its argument first.** The argument runs even
  when the value is present. Use `unwrap_or_else` for anything that is a
  call (Clippy `or_fun_call`).
- **Lock poisoning is advisory.** `PoisonError::into_inner` still gives
  the guard. Under `panic = "abort"` no thread can unwind while holding a
  lock, so poisoning cannot happen. `unsafe` code must never rely on
  poisoning for soundness.
- **Where `unwrap` is fine:** tests, prototypes, and constants, where a
  `const` or `NonZeroU32::MIN` moves the check to compile time.

Lints that check this:
- `unwrap_used` and `expect_used` (restriction): find every call, for a
  scan or a gate on the crates that read untrusted data.
- `unwrap_in_result` and `panic_in_result_fn` (restriction): a panic
  inside a function that already returns `Result`.
- `missing_panics_doc` (pedantic): a public function that can panic needs
  a `# Panics` section.
- In `clippy.toml`, `allow-unwrap-in-tests` and `allow-expect-in-tests`
  exempt the tests.

This rule is design guidance. The language does not forbid `unwrap`, and
Gallant's post argues against banning it outright. Found here: this rule
comes from an external text, fact-checked on 2026-12-23. It is not from a
pass of the hunt; the panic-on-input findings are under
[no-panic-on-untrusted-input](no-panic-on-untrusted-input.md).

## Sources

- The Rust book, to panic or not to panic: https://doc.rust-lang.org/book/ch09-03-to-panic-or-not-to-panic.html
- std `Result` (`unwrap` "generally discouraged", `unwrap_or` eager, `unwrap_or_default`): https://doc.rust-lang.org/std/result/enum.Result.html
- std `error`, common message styles ("expect as precondition"): https://doc.rust-lang.org/std/error/index.html#common-message-styles
- std `Mutex`, poisoning and `PoisonError::into_inner`: https://doc.rust-lang.org/std/sync/struct.Mutex.html#poisoning
- Andrew Gallant, "Using unwrap() in Rust is Okay": https://burntsushi.net/unwrap/
- Clippy `unwrap_used`, `expect_used`, `unwrap_in_result`, `panic_in_result_fn`, `missing_panics_doc`, `or_fun_call`: https://rust-lang.github.io/rust-clippy/master/index.html#unwrap_used
