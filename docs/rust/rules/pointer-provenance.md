# Keep a foreign address an integer; never cast it into a pointer of this process

## Don't

```rust
// an address in another process, handed to process_vm_writev
let remote = iovec { iov_base: guest_addr as *mut c_void, iov_len: len };
```

## Do instead

```rust
#[derive(Clone, Copy)]
pub struct RemotePtr<T> { addr: usize, _t: PhantomData<T> } // cannot be dereferenced here

let remote = iovec {
    iov_base: std::ptr::without_provenance_mut(ptr.addr), // a pointer to nothing here
    iov_len: len,
};
```

## Why

An integer-to-pointer `as` cast claims the result may point into this
process's memory; for an address the kernel interprets in another process,
that is false. `without_provenance_mut` says the pointer is only a number,
and a typed wrapper keeps it from being dereferenced. The provenance lints
are unstable, so this is a review rule, not a gate. Found here: the
remote-memory calls ([pass 23](../ANTIPATTERNS.md#pass-23--2026-12-12)).

## Sources

- std `ptr`, provenance: https://doc.rust-lang.org/std/ptr/index.html#provenance
- std `ptr::without_provenance_mut`: https://doc.rust-lang.org/std/ptr/fn.without_provenance_mut.html
- Found here: [pass 23](../ANTIPATTERNS.md#pass-23--2026-12-12)
