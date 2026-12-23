# Log to stderr, never sync per message, write state only when it changes, keep scratch on tmpfs

## Don't

```rust
let mut log = OpenOptions::new().create(true).append(true).open(dir.join("server.log"))?;
writeln!(log, "{msg}")?;
log.sync_all()?;                                  // a device flush per line
fs::write(prefix.join("etc/passwd"), render(&users))?; // every start, same bytes
fs::set_permissions(&root, Permissions::from_mode(0o555))?; // same mode: new ctime
let scratch = prefix.join("tmp/area-17");         // on the user's disk
```

## Do instead

```rust
eprintln!("{msg}");   // journald or the container runtime stores, caps and batches it
let new = render(&users);
if fs::read(&path).ok().as_deref() != Some(new.as_bytes()) {
    fs::write(&path, &new)?;                      // only when the content changes
}
if fs::metadata(&root)?.permissions().mode() & 0o7777 != 0o555 { /* chmod */ }
let scratch = runtime_dir.join("shm/area-17");    // tmpfs
```

## Why

Identical bytes rewritten still dirty the data and times; a sync per
message turns a cheap buffered write into a device flush. Sync only data
that must survive power loss, in batches. Under a container runtime, set
a log size limit: Docker's `json-file` `max-size` defaults to unlimited.
Check it with a restart test that compares every entry's inode and times.
Found here: a log helper with no caller removed ([pass 28](../ANTIPATTERNS.md#pass-28--2026-12-12)); no
sync calls, and identical state no longer rewritten at each start
([pass 33](../ANTIPATTERNS.md#pass-33--2026-12-19)); the rule in
[HARDENING.md](../HARDENING.md#the-s-checklist-every-step), "Where and how
it writes".

## Sources

- std `File::sync_all`: https://doc.rust-lang.org/std/fs/struct.File.html#method.sync_all
- std `fs::write`: https://doc.rust-lang.org/std/fs/fn.write.html
- Linux tmpfs: https://docs.kernel.org/filesystems/tmpfs.html
- Docker `json-file` driver: https://docs.docker.com/engine/logging/drivers/json-file/
- Found here: [pass 28](../ANTIPATTERNS.md#pass-28--2026-12-12), [pass 33](../ANTIPATTERNS.md#pass-33--2026-12-19)
