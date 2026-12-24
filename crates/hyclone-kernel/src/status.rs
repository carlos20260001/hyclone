//! A guest error status: one of the system's negative `status_t` codes,
//! never `B_OK`.

use core::{fmt, num::NonZeroI32};

/// A failed call's `status_t`. Success is not a `Status`: it is the `Ok`
/// of a `Result<_, Status>`, and turns into `B_OK` on the wire. The value
/// cannot be zero, so `Err(B_OK)` cannot be written.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Status(NonZeroI32);

impl Status {
    /// `B_BAD_VALUE`.
    pub const BAD_VALUE: Self = Self::from_code(haiku_abi::B_BAD_VALUE);
    /// `B_WOULD_BLOCK`.
    pub const WOULD_BLOCK: Self = Self::from_code(haiku_abi::B_WOULD_BLOCK);
    /// `B_TIMED_OUT`.
    pub const TIMED_OUT: Self = Self::from_code(haiku_abi::B_TIMED_OUT);
    /// `B_INTERRUPTED`.
    pub const INTERRUPTED: Self = Self::from_code(haiku_abi::B_INTERRUPTED);
    /// `B_NOT_ALLOWED`.
    pub const NOT_ALLOWED: Self = Self::from_code(haiku_abi::B_NOT_ALLOWED);
    /// `B_BAD_ADDRESS`.
    pub const BAD_ADDRESS: Self = Self::from_code(haiku_abi::B_BAD_ADDRESS);
    /// `B_BAD_PORT_ID`.
    pub const BAD_PORT_ID: Self = Self::from_code(haiku_abi::B_BAD_PORT_ID);
    /// `B_BAD_SEM_ID`.
    pub const BAD_SEM_ID: Self = Self::from_code(haiku_abi::B_BAD_SEM_ID);
    /// `B_BAD_TEAM_ID`.
    pub const BAD_TEAM_ID: Self = Self::from_code(haiku_abi::B_BAD_TEAM_ID);
    /// `B_NAME_NOT_FOUND`.
    pub const NAME_NOT_FOUND: Self = Self::from_code(haiku_abi::B_NAME_NOT_FOUND);
    /// `B_BAD_THREAD_ID`.
    pub const BAD_THREAD_ID: Self = Self::from_code(haiku_abi::B_BAD_THREAD_ID);
    /// `B_NO_MEMORY`.
    pub const NO_MEMORY: Self = Self::from_code(haiku_abi::B_NO_MEMORY);
    /// `B_NO_MORE_FDS`.
    pub const NO_MORE_FDS: Self = Self::from_code(haiku_abi::B_NO_MORE_FDS);
    /// `ESRCH`, as the guest sees it.
    pub const NO_SUCH_PROCESS: Self = Self::from_code(haiku_abi::HAIKU_POSIX_ESRCH);
    /// `ENOSYS`, as the guest sees it.
    pub const NOT_IMPLEMENTED: Self = Self::from_code(haiku_abi::HAIKU_POSIX_ENOSYS);

    /// The status for an error `code`. For the constants above; a zero
    /// code (`B_OK`) is a compile-time error there.
    ///
    /// # Panics
    ///
    /// If `code` is 0, which is success, not an error.
    #[must_use]
    pub const fn from_code(code: i32) -> Self {
        match NonZeroI32::new(code) {
            Some(code) => Self(code),
            None => panic!("B_OK is not an error status"),
        }
    }

    /// The status for a code received from elsewhere: `None` for `B_OK`.
    #[must_use]
    pub const fn new(code: i32) -> Option<Self> {
        match NonZeroI32::new(code) {
            Some(code) => Some(Self(code)),
            None => None,
        }
    }

    /// The `status_t` value.
    #[must_use]
    pub const fn code(self) -> i32 {
        self.0.get()
    }
}

impl fmt::Debug for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Status({:#x})", self.code())
    }
}

impl From<Status> for i32 {
    fn from(status: Status) -> Self {
        status.code()
    }
}

/// The wire's status word for an outcome: `B_OK` or the error's code.
#[must_use]
pub fn status_word<T>(result: &Result<T, Status>) -> i32 {
    match result {
        Ok(_) => haiku_abi::B_OK,
        Err(status) => status.code(),
    }
}

#[cfg(test)]
mod tests {
    use super::{Status, status_word};

    #[test]
    fn b_ok_is_not_an_error() {
        assert_eq!(Status::new(haiku_abi::B_OK), None);
        assert_eq!(Status::new(haiku_abi::B_BAD_VALUE), Some(Status::BAD_VALUE));
    }

    #[test]
    fn codes_round_trip_to_the_wire() {
        assert_eq!(Status::TIMED_OUT.code(), haiku_abi::B_TIMED_OUT);
        assert_eq!(i32::from(Status::BAD_PORT_ID), haiku_abi::B_BAD_PORT_ID);
        assert_eq!(status_word(&Ok::<(), Status>(())), haiku_abi::B_OK);
        assert_eq!(
            status_word(&Err::<(), _>(Status::NOT_ALLOWED)),
            haiku_abi::B_NOT_ALLOWED
        );
    }

    #[test]
    fn a_status_is_as_small_as_its_code() {
        assert_eq!(size_of::<Status>(), size_of::<i32>());
        // NonZero gives `Option<Status>` the same size too.
        assert_eq!(size_of::<Option<Status>>(), size_of::<i32>());
    }
}
