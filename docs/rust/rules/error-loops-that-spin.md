# In a retry loop, classify the error; never retry without making the next try different

## Don't

```rust
loop {
    match listener.accept() {
        Ok((conn, _)) => serve(conn),
        Err(_) => continue, // out of descriptors: fails at once, 100% CPU for ever
    }
}
```

## Do instead

```rust
loop {
    match listener.accept() {
        Ok((conn, _)) => serve(conn),
        Err(e) if e.kind() == ErrorKind::Interrupted => {}       // retry now
        Err(e) if matches!(e.raw_os_error(), Some(libc::ECONNABORTED)) => {}
        Err(e) if matches!(e.raw_os_error(),
                           Some(libc::EMFILE | libc::ENFILE | libc::ENOBUFS | libc::ENOMEM)) => {
            exhausted.observe(true);                // logged once (bounded logging)
            thread::sleep(Duration::from_millis(50)); // give the resource time to free
        }
        Err(e) => return Err(e),                    // the listener is unusable: stop
    }
}
```

## Why

An error that does not depend on time (a closed socket) or that is cleared
only by time (descriptor exhaustion) turns `continue` into a busy loop.
Retry only what a retry can fix, wait before retrying what time fixes, and
end on the rest. Found here: the accept loop ([pass 14](../ANTIPATTERNS.md#pass-14--2026-12-09)).

## Sources

- std `io::ErrorKind`: https://doc.rust-lang.org/std/io/enum.ErrorKind.html
- accept(2), errors: https://man7.org/linux/man-pages/man2/accept.2.html
- Found here: [pass 14](../ANTIPATTERNS.md#pass-14--2026-12-09)
