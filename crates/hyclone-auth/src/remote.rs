use std::{marker::PhantomData, sync::Arc};

use crate::{AuthError, PidFd, ThreadHandle};

/// Types that are plain bytes: any bit pattern is a valid value, there are no
/// pointers, references or padding that must not be read. Only these may be
/// copied to or from another process.
///
/// # Safety
///
/// Implement only for types with no padding, no invalid bit patterns and no
/// pointers into this process.
pub unsafe trait Plain: Copy + 'static {}

// SAFETY: integers have no padding and accept every bit pattern.
unsafe impl Plain for u8 {}
// SAFETY: as above.
unsafe impl Plain for i8 {}
// SAFETY: as above.
unsafe impl Plain for u16 {}
// SAFETY: as above.
unsafe impl Plain for i16 {}
// SAFETY: as above.
unsafe impl Plain for u32 {}
// SAFETY: as above.
unsafe impl Plain for i32 {}
// SAFETY: as above.
unsafe impl Plain for u64 {}
// SAFETY: as above.
unsafe impl Plain for i64 {}
// SAFETY: arrays of plain values are plain.
unsafe impl<T: Plain, const N: usize> Plain for [T; N] {}

/// An address in a client process. It cannot be dereferenced in the server;
/// only [`ProcessHandle::read`] and [`ProcessHandle::write`] use it.
#[derive(Debug, PartialEq, Eq)]
pub struct RemotePtr<T> {
    address: usize,
    _type: PhantomData<fn() -> T>,
}

impl<T> Clone for RemotePtr<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for RemotePtr<T> {}

impl<T> RemotePtr<T> {
    /// The address a client sent. Nothing is trusted about it: it is only a
    /// number until a handle uses it.
    #[must_use]
    pub const fn new(address: usize) -> Self {
        Self {
            address,
            _type: PhantomData,
        }
    }

    /// The address.
    #[must_use]
    pub const fn address(self) -> usize {
        self.address
    }
}

/// Access to the memory of one authenticated, live process. Only a
/// [`Registry`](crate::Registry) creates handles.
#[derive(Debug, Clone)]
pub struct ProcessHandle {
    pidfd: Arc<PidFd>,
}

impl ProcessHandle {
    pub(crate) fn new(pidfd: Arc<PidFd>) -> Self {
        Self { pidfd }
    }

    /// The process id.
    #[must_use]
    pub fn pid(&self) -> i32 {
        self.pidfd.pid()
    }

    /// Whether the process is still alive.
    #[must_use]
    pub fn is_alive(&self) -> bool {
        self.pidfd.is_alive()
    }

    /// Sends a signal to the whole process.
    ///
    /// # Errors
    ///
    /// The process has exited, or the signal is not permitted.
    pub fn signal(&self, signal: i32) -> Result<(), AuthError> {
        self.pidfd.send_signal(signal)
    }

    /// Sends a signal to one of the process's threads, and to no other
    /// ([`PidFd::send_thread_signal`]).
    ///
    /// # Errors
    ///
    /// `tid` is not a live thread of the process, or the signal is not
    /// permitted.
    pub fn signal_thread(&self, tid: i32, signal: i32) -> Result<(), AuthError> {
        self.pidfd.send_thread_signal(tid, signal)
    }

    /// A handle on `tid`, a live thread of the process ([`ThreadHandle`]).
    ///
    /// # Errors
    ///
    /// `tid` is not a live thread of the live process.
    pub fn thread(&self, tid: i32) -> Result<ThreadHandle, AuthError> {
        ThreadHandle::open(&self.pidfd, tid)
    }

    /// A copy of the process's descriptor `fd` ([`PidFd::get_fd`]).
    ///
    /// # Errors
    ///
    /// The process has exited, has no such descriptor, or may not be traced.
    pub fn duplicate_fd(&self, fd: i32) -> Result<std::os::fd::OwnedFd, AuthError> {
        self.pidfd.get_fd(fd)
    }

    /// Reads a value from the process.
    ///
    /// # Errors
    ///
    /// The process has died, or the address is not readable.
    pub fn read<T: Plain>(&self, pointer: RemotePtr<T>) -> Result<T, AuthError> {
        let mut value = std::mem::MaybeUninit::<T>::zeroed();
        // SAFETY: `value` provides size_of::<T>() writable bytes.
        let bytes = unsafe {
            std::slice::from_raw_parts_mut(value.as_mut_ptr().cast::<u8>(), size_of::<T>())
        };
        self.read_bytes(pointer.address, bytes)?;
        // SAFETY: every byte was written by the read above, and `T: Plain`
        // accepts any bit pattern.
        Ok(unsafe { value.assume_init() })
    }

    /// Writes a value into the process.
    ///
    /// # Errors
    ///
    /// The process has died, or the address is not writable.
    pub fn write<T: Plain>(&self, pointer: RemotePtr<T>, value: &T) -> Result<(), AuthError> {
        // SAFETY: `value` is a valid T of size_of::<T>() bytes, and T: Plain
        // has no padding, so every byte is initialised.
        let bytes = unsafe {
            std::slice::from_raw_parts(std::ptr::from_ref(value).cast::<u8>(), size_of::<T>())
        };
        self.write_bytes(pointer.address, bytes)
    }

    /// Reads `buffer.len()` bytes at `address`.
    ///
    /// # Errors
    ///
    /// The process has died, or the range is not readable.
    pub fn read_bytes(&self, address: usize, buffer: &mut [u8]) -> Result<(), AuthError> {
        if buffer.is_empty() {
            return Ok(());
        }
        if !self.is_alive() {
            return Err(AuthError::NotAuthenticated(self.pid()));
        }
        let local = libc::iovec {
            iov_base: buffer.as_mut_ptr().cast(),
            iov_len: buffer.len(),
        };
        let remote = libc::iovec {
            // An address in the other process, never dereferenced here: a
            // pointer without provenance, not one into this process.
            iov_base: std::ptr::without_provenance_mut(address),
            iov_len: buffer.len(),
        };
        // SAFETY: the local iovec covers `buffer`, which is writable for its
        // length; the remote one is only used by the kernel, which checks it.
        let done = unsafe {
            libc::process_vm_readv(self.pid(), &raw const local, 1, &raw const remote, 1, 0)
        };
        Self::finish(done, buffer.len(), "process_vm_readv")
    }

    /// Writes `bytes` at `address`.
    ///
    /// # Errors
    ///
    /// The process has died, or the range is not writable.
    pub fn write_bytes(&self, address: usize, bytes: &[u8]) -> Result<(), AuthError> {
        if bytes.is_empty() {
            return Ok(());
        }
        if !self.is_alive() {
            return Err(AuthError::NotAuthenticated(self.pid()));
        }
        let local = libc::iovec {
            iov_base: bytes.as_ptr().cast_mut().cast(),
            iov_len: bytes.len(),
        };
        let remote = libc::iovec {
            // An address in the other process, never dereferenced here: a
            // pointer without provenance, not one into this process.
            iov_base: std::ptr::without_provenance_mut(address),
            iov_len: bytes.len(),
        };
        // SAFETY: the local iovec covers `bytes`, which the kernel only reads;
        // the remote one is only used by the kernel, which checks it.
        let done = unsafe {
            libc::process_vm_writev(self.pid(), &raw const local, 1, &raw const remote, 1, 0)
        };
        Self::finish(done, bytes.len(), "process_vm_writev")
    }

    fn finish(done: isize, wanted: usize, call: &'static str) -> Result<(), AuthError> {
        if done < 0 {
            return Err(AuthError::last_os(call));
        }
        let done = done.unsigned_abs();
        if done != wanted {
            return Err(AuthError::Partial { done, wanted });
        }
        Ok(())
    }
}
