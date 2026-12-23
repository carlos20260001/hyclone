# Check what an inherited or received handle is before adopting it

## Don't

```rust
if env::var("LISTEN_FDS").as_deref() == Ok("1") {
    // SAFETY: systemd passed it.  (Or whoever set the variable did.)
    let listener = unsafe { UnixListener::from_raw_fd(3) };
}
let fd = pidfd_getfd(&pidfd, guest_fd)?;  // a socket? a pipe? a pidfd?
held.push(fd);
```

## Do instead

```rust
// sys.rs: SO_DOMAIN == AF_UNIX, SO_TYPE == SOCK_STREAM, SO_ACCEPTCONN set,
// then FD_CLOEXEC; anything else is refused and a fresh socket is made.
let listener = sys::adopt_listener(3)?;

let file = File::from(pidfd_getfd(&pidfd, guest_fd)?);
if !file.metadata()?.file_type().is_file() { return Err(B_BAD_VALUE) }
```

## Why

An environment variable or a peer can name any descriptor; adopting the
wrong kind breaks invariants elsewhere (a held socket keeps a connection
alive), and a descriptor left without close-on-exec leaks into every
program started later. Found here: socket activation took fd 3 on the
word of two variables ([pass 14](../ANTIPATTERNS.md#pass-14--2026-12-09)); passed descriptors stayed open
across `exec` ([pass 17](../ANTIPATTERNS.md#pass-17--2026-12-11)), and `dup2(fd, fd)` does not clear the
flag ([pass 25](../ANTIPATTERNS.md#pass-25--2026-12-12)); `share_area` held any descriptor
([pass 29](../ANTIPATTERNS.md#pass-29--2026-12-13)).

## Sources

- std `FromRawFd::from_raw_fd` (Safety: the descriptor must be open and owned): https://doc.rust-lang.org/std/os/fd/trait.FromRawFd.html#tymethod.from_raw_fd
- std `OwnedFd`: https://doc.rust-lang.org/std/os/fd/struct.OwnedFd.html
- std `FileType::is_file`: https://doc.rust-lang.org/std/fs/struct.FileType.html#method.is_file
- Found here: [pass 14](../ANTIPATTERNS.md#pass-14--2026-12-09), [pass 17](../ANTIPATTERNS.md#pass-17--2026-12-11), [pass 25](../ANTIPATTERNS.md#pass-25--2026-12-12), [pass 29](../ANTIPATTERNS.md#pass-29--2026-12-13)
