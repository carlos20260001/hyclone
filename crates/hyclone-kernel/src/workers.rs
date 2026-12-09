use std::{
    io,
    sync::{Arc, Condvar, Mutex, PoisonError},
    thread::{Builder, JoinHandle},
};

/// Limits how many servercalls run at once, like the C++ server's
/// `server_remaining_workers`: every call runs on its own thread, but only
/// `limit` run at a time. A call that blocks on a kernel object gives its slot
/// back while it waits ([`Workers::blocking`]), so blocked readers cannot
/// starve the writers they wait for.
///
/// Slots are guards: a slot is given back when its guard is dropped, so a
/// call that returns early or panics (in a build that unwinds) cannot leak
/// one.
#[derive(Debug, Clone)]
pub struct Workers {
    inner: Arc<(Mutex<usize>, Condvar)>,
}

/// A slot held: given back on drop.
struct Slot<'a>(&'a Workers);

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        self.0.give();
    }
}

/// A slot given up for a blocking wait: taken back on drop.
struct GivenUp<'a>(&'a Workers);

impl Drop for GivenUp<'_> {
    fn drop(&mut self) {
        self.0.take();
    }
}

impl Workers {
    /// A pool that runs at most `limit` calls at once.
    #[must_use]
    pub fn new(limit: usize) -> Self {
        Self {
            inner: Arc::new((Mutex::new(limit.max(1)), Condvar::new())),
        }
    }

    fn take(&self) {
        let (free, freed) = &*self.inner;
        let mut free = free.lock().unwrap_or_else(PoisonError::into_inner);
        while *free == 0 {
            free = freed.wait(free).unwrap_or_else(PoisonError::into_inner);
        }
        *free -= 1;
    }

    fn give(&self) {
        let (free, freed) = &*self.inner;
        *free.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        freed.notify_one();
    }

    /// Waits for a free slot and holds it until the guard is dropped.
    fn slot(&self) -> Slot<'_> {
        self.take();
        Slot(self)
    }

    /// The number of free slots right now.
    #[must_use]
    pub fn free(&self) -> usize {
        *self.inner.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs `call` on a new thread once a slot is free (`server_worker_run`).
    ///
    /// # Errors
    ///
    /// The system refused a new thread; the call does not run. (Unlike
    /// `std::thread::spawn`, which would panic, and so abort the server.)
    pub fn spawn(&self, call: impl FnOnce() + Send + 'static) -> io::Result<JoinHandle<()>> {
        let workers = self.clone();
        Builder::new().spawn(move || {
            let _slot = workers.slot();
            call();
        })
    }

    /// Runs `call` on the current thread once a slot is free, for a call
    /// that already has its own thread (one per connection).
    pub fn run<R>(&self, call: impl FnOnce() -> R) -> R {
        let _slot = self.slot();
        call()
    }

    /// Runs `wait`, a blocking wait, with this call's slot given back
    /// (`server_worker_run_wait`). Must only be called from a call started by
    /// [`Workers::spawn`] or [`Workers::run`], which holds a slot.
    pub fn blocking<R>(&self, wait: impl FnOnce() -> R) -> R {
        self.give();
        let _retake = GivenUp(self);
        wait()
    }
}
