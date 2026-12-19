//! The per-user runtime directory: socket, shared memory, log. The Rust port
//! of `server_runtime.cpp` and the runtime parts of `server_memory.cpp` and
//! `server_main.cpp` (the fork's phase 1, F3).

use std::{
    os::{
        fd::{AsFd, OwnedFd},
        unix::net::UnixListener,
    },
    path::{Path, PathBuf},
};

use crate::{
    Refusal, ServerError,
    sys::{self, Unlink},
};

/// The socket's name in the runtime directory.
pub const SOCKET: &str = "server.sock";
/// The shared-memory directory's name.
pub const SHM: &str = "shm";
/// The directory of `ramfs` volumes.
pub const RAMFS: &str = "ramfs";
/// The log of a detached server.
pub const LOG: &str = "server.log";

/// The runtime directory: `HYCLONE_RUNTIME_DIR` when it is an absolute path,
/// otherwise `/run/user/<uid>/hyclone` (as `shared_headers/hyclone_paths.h`).
#[must_use]
pub fn default_path() -> PathBuf {
    match std::env::var_os("HYCLONE_RUNTIME_DIR") {
        Some(dir) if Path::new(&dir).is_absolute() => PathBuf::from(dir),
        _ => PathBuf::from(format!("/run/user/{}/hyclone", sys::user().0)),
    }
}

/// The runtime directory, opened and checked: owned by this user, mode 0700,
/// not a symlink. Everything inside is reached relative to it.
#[derive(Debug)]
pub struct RuntimeDir {
    path: PathBuf,
    dir: OwnedFd,
}

impl RuntimeDir {
    /// Creates (if needed), opens and checks the directory at `path`.
    ///
    /// # Errors
    ///
    /// The parent cannot be opened, or the directory is a symlink, belongs to
    /// another user, or is accessible to others.
    pub fn open(path: &Path) -> Result<Self, ServerError> {
        use std::os::unix::ffi::OsStrExt;

        let name = path
            .file_name()
            .ok_or_else(|| ServerError::refused(path, Refusal::NoName))?;
        let parent = path.parent().unwrap_or(Path::new("/"));
        let parent_fd = sys::open_dir(None, parent.as_os_str().as_bytes(), false)
            .map_err(ServerError::io("open", parent))?;
        sys::make_dir(parent_fd.as_fd(), name.as_bytes(), 0o700)
            .map_err(ServerError::io("create", path))?;
        let dir = sys::open_dir(Some(parent_fd.as_fd()), name.as_bytes(), true)
            .map_err(|_| ServerError::refused(path, Refusal::NotADirectory))?;
        let (owner, mode) =
            sys::owner_and_mode(dir.as_fd()).map_err(ServerError::io("check", path))?;
        let uid = sys::user().0;
        if owner != uid || mode & 0o077 != 0 {
            return Err(ServerError::refused(path, Refusal::OwnerOrMode { uid }));
        }
        Ok(Self {
            path: path.to_path_buf(),
            dir,
        })
    }

    /// The directory's path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Creates or reuses `shm/` (checked like the directory itself) and
    /// empties it of a previous server's areas, without following links.
    ///
    /// # Errors
    ///
    /// `shm` cannot be created, or is not a directory owned by this user.
    pub fn prepare_shm(&self) -> Result<OwnedFd, ServerError> {
        let uid = sys::user().0;
        let refuse = || ServerError::refused(self.path.join(SHM), Refusal::OwnerOrMode { uid });
        sys::make_dir(self.dir.as_fd(), SHM.as_bytes(), 0o700).map_err(|_| refuse())?;
        let shm =
            sys::open_dir(Some(self.dir.as_fd()), SHM.as_bytes(), true).map_err(|_| refuse())?;
        let (owner, _) = sys::owner_and_mode(shm.as_fd()).map_err(|_| refuse())?;
        if owner != uid {
            return Err(refuse());
        }
        sys::set_mode(shm.as_fd(), 0o700).map_err(|_| refuse())?;
        clear(&shm);
        Ok(shm)
    }

    /// Creates or reuses `ramfs/` (checked like `shm/`), where `ramfs`
    /// volumes get their directories, and empties it of a previous
    /// server's volumes, without following links. Returns it and its path.
    ///
    /// # Errors
    ///
    /// `ramfs` cannot be created, or is not a directory owned by this user.
    pub fn prepare_ramfs(&self) -> Result<(OwnedFd, PathBuf), ServerError> {
        let uid = sys::user().0;
        let path = self.path.join(RAMFS);
        let refuse = || ServerError::refused(self.path.join(RAMFS), Refusal::OwnerOrMode { uid });
        sys::make_dir(self.dir.as_fd(), RAMFS.as_bytes(), 0o700).map_err(|_| refuse())?;
        let ramfs =
            sys::open_dir(Some(self.dir.as_fd()), RAMFS.as_bytes(), true).map_err(|_| refuse())?;
        let (owner, _) = sys::owner_and_mode(ramfs.as_fd()).map_err(|_| refuse())?;
        if owner != uid {
            return Err(refuse());
        }
        sys::set_mode(ramfs.as_fd(), 0o700).map_err(|_| refuse())?;
        clear(&ramfs);
        Ok((ramfs, path))
    }

    /// Detaches the server from its terminal and parent (the C++ server
    /// without `--foreground`): `daemon(0, 0)`, then the standard error
    /// stream goes to [`LOG`] in this directory (truncated, mode 0600, no
    /// symlink followed). The process that returns is a new one, so call
    /// this before the socket exists and before any thread is started:
    /// clients name the serving process as their only allowed tracer
    /// (`get_server_pid`). Paths given relative to the working directory
    /// must be resolved first (it becomes `/`).
    ///
    /// # Errors
    ///
    /// `daemon` failed (the process did not detach). A log that cannot be
    /// opened is reported on the old standard error and not an error.
    pub fn detach(&self) -> Result<(), ServerError> {
        sys::daemonize().map_err(ServerError::io("detach from", &self.path))?;
        if let Err(e) = sys::redirect_stderr_to(self.dir.as_fd(), LOG.as_bytes()) {
            eprintln!(
                "hyclone_server: cannot open {}: {e}",
                self.path.join(LOG).display()
            );
        }
        Ok(())
    }

    /// The socket systemd passed (socket activation), if any: take it
    /// before [`RuntimeDir::detach`], which changes the process id the
    /// activation variables name; [`RuntimeDir::listen`] then uses it.
    #[must_use]
    pub fn take_activation(&self) -> Option<UnixListener> {
        sys::activation_socket()
    }

    /// The listening socket: systemd's (socket activation) or a new one at
    /// `server.sock`, accessible to its owner only. A stale socket is
    /// replaced; anything else at that name is an error.
    ///
    /// # Errors
    ///
    /// Something other than a socket is at the socket's name, or binding fails.
    pub fn listen(&self) -> Result<UnixListener, ServerError> {
        if let Some(listener) = sys::activation_socket() {
            return Ok(listener);
        }
        let path = self.path.join(SOCKET);
        match sys::is_socket_at(self.dir.as_fd(), SOCKET.as_bytes()) {
            Ok(None) => {}
            Ok(Some(true)) => {
                sys::unlink_at(self.dir.as_fd(), SOCKET.as_bytes(), Unlink::File)
                    .map_err(ServerError::io("remove", &path))?;
            }
            Ok(Some(false)) => {
                return Err(ServerError::refused(path, Refusal::NotASocket));
            }
            Err(e) => return Err(ServerError::io("check", &path)(e)),
        }
        sys::listen_private(&path).map_err(ServerError::io("bind", &path))
    }
}

/// Empties a directory without following symlinks.
fn clear(dir: &OwnedFd) {
    let Ok(names) = sys::list_dir(dir.as_fd()) else {
        return;
    };
    for name in names {
        if sys::unlink_at(dir.as_fd(), &name, Unlink::File).is_ok() {
            continue;
        }
        if let Ok(child) = sys::open_dir(Some(dir.as_fd()), &name, true) {
            clear(&child);
            let _ = sys::unlink_at(dir.as_fd(), &name, Unlink::Directory);
        }
    }
}
