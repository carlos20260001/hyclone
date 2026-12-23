# Memory another process can write is hostile: no references into it, copy and re-check

## Don't

```rust
// SAFETY: the mapping is valid for its length.  (It is, but the peer writes it.)
let header: &RingHeader = unsafe { &*map.as_ptr().cast::<RingHeader>() };
let start = usize::try_from(header.head)?;   // checked...
let msg = &bytes[start..start + header.len as usize]; // ...then read again, changed
```

## Do instead

```rust
let head = shared.load_u32(HEAD)?;            // bounds-checked atomic word read: a copy
let len = shared.load_u32(LEN)?;
let range = checked_range(head, len, RING)?;  // validated after reading, used as read
let msg = shared.copy_out(range)?;            // copied out, never borrowed
```

## Why

A `&T` or `&[u8]` promises that the bytes do not change while it lives; a
writer in another process breaks that promise, which is undefined
behaviour, and any value read twice may differ between the check and the
use. Access shared mappings only through a type that reads and writes
words atomically with bounds checks, and treat every value read as fresh
untrusted input. Found here: the messaging areas ([pass 32](../ANTIPATTERNS.md#pass-32--2026-12-19)).

## Sources

- std `slice::from_raw_parts` (Safety: the memory must not be mutated while the slice lives): https://doc.rust-lang.org/std/slice/fn.from_raw_parts.html#safety
- The Rustonomicon, aliasing: https://doc.rust-lang.org/nomicon/aliasing.html
- std atomics: https://doc.rust-lang.org/std/sync/atomic/index.html
- Found here: [pass 32](../ANTIPATTERNS.md#pass-32--2026-12-19)
