use std::sync::{Arc, Condvar, Mutex, PoisonError};

/// Limits how many servercalls run at once, like the C++ server's
/// `server_remaining_workers`: every call runs on its own thread, but only
/// `limit` run at a time. A call that blocks on a kernel object gives its slot
/// back while it waits ([`Workers::blocking`]), so blocked readers cannot
/// starve the writers they wait for.
#[derive(Debug, Clone)]
pub struct Workers {
    inner: Arc<(Mutex<usize>, Condvar)>,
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

    /// The number of free slots right now.
    #[must_use]
    pub fn free(&self) -> usize {
        *self.inner.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs `call` on a new thread once a slot is free (`server_worker_run`).
    pub fn spawn(&self, call: impl FnOnce() + Send + 'static) -> std::thread::JoinHandle<()> {
        let workers = self.clone();
        std::thread::spawn(move || {
            workers.take();
            call();
            workers.give();
        })
    }

    /// Runs `call` on the current thread once a slot is free, for a call
    /// that already has its own thread (one per connection).
    pub fn run<R>(&self, call: impl FnOnce() -> R) -> R {
        self.take();
        let result = call();
        self.give();
        result
    }

    /// Runs `wait`, a blocking wait, with this call's slot given back
    /// (`server_worker_run_wait`). Must only be called from a call started by
    /// [`Workers::spawn`], or with a slot otherwise taken.
    pub fn blocking<R>(&self, wait: impl FnOnce() -> R) -> R {
        self.give();
        let result = wait();
        self.take();
        result
    }
}
