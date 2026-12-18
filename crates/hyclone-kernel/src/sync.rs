//! The synchronisation types of the kernel objects ([`crate::Port`],
//! [`crate::Semaphore`], [`crate::Workers`], [`crate::ThreadEvents`],
//! [`crate::TeamEvents`]).
//!
//! In every build the server uses, these are the standard library's. In the
//! crate's own test build with `--cfg loom` (`tools/run-checks.sh loom`) they
//! are the model checker's, so that `models` can explore every interleaving
//! of their locks, waits and wake-ups (docs/rust/HARDENING.md, tooling item
//! 7). `loom` is a development dependency, so only the test build (`test`)
//! may switch: a plain `--cfg loom` build of the library, as a dependency of
//! another crate or an integration test, keeps the standard types.

#[cfg(all(loom, test))]
pub(crate) use loom::{
    sync::{Arc, Condvar, Mutex, MutexGuard},
    thread::{Builder, JoinHandle},
};
#[cfg(not(all(loom, test)))]
pub(crate) use std::{
    sync::{Arc, Condvar, Mutex, MutexGuard},
    thread::{Builder, JoinHandle},
};
