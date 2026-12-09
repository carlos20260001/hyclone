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
    ServerError,
    sys::{self, Unlink},
};

/// The socket's name in the runtime directory.
pub const SOCKET: &str = "server.sock";
/// The shared-memory directory's name.
pub const SHM: &str = "shm";
/// The log's name.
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
            .ok_or_else(|| ServerError::Runtime(format!("{}: no name", path.display())))?;
        let parent = path.parent().unwrap_or(Path::new("/"));
        let parent_fd = sys::open_dir(None, parent.as_os_str().as_bytes(), false)
            .map_err(|e| ServerError::Runtime(format!("cannot open {}: {e}", parent.display())))?;
        sys::make_dir(parent_fd.as_fd(), name.as_bytes(), 0o700)
            .map_err(|e| ServerError::Runtime(format!("cannot create {}: {e}", path.display())))?;
        let dir = sys::open_dir(Some(parent_fd.as_fd()), name.as_bytes(), true).map_err(|_| {
            ServerError::Runtime(format!(
                "refusing to use {}: not a directory (symlinks are not followed)",
                path.display()
            ))
        })?;
        let (owner, mode) = sys::owner_and_mode(dir.as_fd())
            .map_err(|e| ServerError::Runtime(format!("{}: {e}", path.display())))?;
        if owner != sys::user().0 || mode & 0o077 != 0 {
            return Err(ServerError::Runtime(format!(
                "refusing to use {}: it must be owned by uid {} with mode 0700",
                path.display(),
                sys::user().0
            )));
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
        let refuse = || {
            ServerError::Runtime(format!(
                "refusing to use {}/{SHM}: not a directory owned by this user",
                self.path.display()
            ))
        };
        sys::make_dir(self.dir.as_fd(), SHM.as_bytes(), 0o700).map_err(|_| refuse())?;
        let shm =
            sys::open_dir(Some(self.dir.as_fd()), SHM.as_bytes(), true).map_err(|_| refuse())?;
        let (owner, _) = sys::owner_and_mode(shm.as_fd()).map_err(|_| refuse())?;
        if owner != sys::user().0 {
            return Err(refuse());
        }
        sys::set_mode(shm.as_fd(), 0o700).map_err(|_| refuse())?;
        clear(&shm);
        Ok(shm)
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
                    .map_err(|e| ServerError::Runtime(format!("{}: {e}", path.display())))?;
            }
            Ok(Some(false)) => {
                return Err(ServerError::Runtime(format!(
                    "{} exists and is not a socket",
                    path.display()
                )));
            }
            Err(e) => return Err(ServerError::Runtime(format!("{}: {e}", path.display()))),
        }
        sys::listen_private(&path)
            .map_err(|e| ServerError::Runtime(format!("bind {}: {e}", path.display())))
    }

    /// Opens `server.log` for writing (not following a symlink).
    ///
    /// # Errors
    ///
    /// The log cannot be created.
    pub fn open_log(&self) -> Result<std::fs::File, ServerError> {
        sys::create_file(self.dir.as_fd(), LOG.as_bytes(), 0o600)
            .map_err(|e| ServerError::Runtime(format!("{}/{LOG}: {e}", self.path.display())))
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
