# Bound every log line a client, a loop or a lasting condition can repeat

## Don't

```rust
fn debug_output(&self, text: &[u8]) {
    eprintln!("guest: {}", String::from_utf8_lossy(text)); // per call, unbounded size
}
loop { if out_of_slots() { eprintln!("out of slots") } }  // every pass while it lasts
for p in &installed { eprintln!("Keeping {p}") }          // replays old state each start
```

## Do instead

```rust
if self.limit.allow() {                       // a burst, then a few per window;
    eprintln!("guest: {}", shown(text, 1024)); // the dropped count is reported
}                                              // shown: truncated, non-printable escaped
out_of_slots.observe(full);                    // logged when it appears and when it clears
if self.repeats.first(text) { /* … */ }        // the same message once per run
eprintln!("{} packages kept", installed.len()); // a count, not a replay
```

## Why

Generated or ported code tends to log every event and every failure; a
client calling in a loop then fills the disk and buries the one useful
line. List each log call with what triggers it: nothing a client can
trigger per call logs unconditionally, a loop logs a change of state
rather than a state, and nothing carries over between runs. A structured
log must keep the same bounds. Found here: the server's log calls
([pass 33](../ANTIPATTERNS.md#pass-33--2026-12-19)) and the guest syscall layer, where one case wrote
23 MB in 40 s ([pass 34](../ANTIPATTERNS.md#pass-34--2026-12-21)); the rule in
[HARDENING.md](../HARDENING.md#the-s-checklist-every-step), "Bounded
logging".

## Sources

- std `eprintln!`: https://doc.rust-lang.org/std/macro.eprintln.html
- journald.conf, `RateLimitIntervalSec=`: https://www.freedesktop.org/software/systemd/man/latest/journald.conf.html
- Found here: [pass 33](../ANTIPATTERNS.md#pass-33--2026-12-19), [pass 34](../ANTIPATTERNS.md#pass-34--2026-12-21), [Next categories](../ANTIPATTERNS.md#next-categories)
