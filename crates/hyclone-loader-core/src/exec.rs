//! What `exec` and `spawn` hand to the next process (`loader_exec.cpp`,
//! `loader_spawn.cpp`).
//!
//! A guest program is started by the loader itself, with the state a new
//! process needs on its command line (`crate::options`). A host program
//! gets host paths: its own path, its first argument when absolute, and
//! `PATH`, whose guest-only parts (those listed in `HPATH`) are dropped.

/// The flattened arguments of the `exec` and `spawn` hostcalls:
/// `argc` arguments, a null, `envc` environment entries, a null.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Flat {
    /// The arguments.
    pub args: Vec<Vec<u8>>,
    /// The environment.
    pub env: Vec<Vec<u8>>,
}

/// The state an exec'd or spawned loader is given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Handoff<'a> {
    /// The prefix's host path.
    pub prefix: &'a [u8],
    /// The guest's working directory.
    pub cwd: &'a [u8],
    /// The guest's root directory.
    pub root: &'a [u8],
}

fn number(n: i64) -> Vec<u8> {
    n.to_string().into_bytes()
}

fn tail(handoff: &Handoff<'_>, args: &[Vec<u8>]) -> Vec<Vec<u8>> {
    let mut out = vec![
        b"--prefix".to_vec(),
        handoff.prefix.to_vec(),
        b"--cwd".to_vec(),
        handoff.cwd.to_vec(),
        b"--root".to_vec(),
        handoff.root.to_vec(),
        b"--no-expand".to_vec(),
    ];
    out.extend(args.iter().cloned());
    out
}

/// The loader's arguments to `exec` a guest program: `umask` and the
/// debugger's state are kept.
pub fn exec_argv(
    loader: &[u8],
    umask: i64,
    debugger: &[u8],
    handoff: &Handoff<'_>,
    args: &[Vec<u8>],
) -> Vec<Vec<u8>> {
    let mut out = vec![
        loader.to_vec(),
        b"--umask".to_vec(),
        number(umask),
        b"--debugger".to_vec(),
        debugger.to_vec(),
    ];
    out.extend(tail(handoff, args));
    out
}

/// The loader's arguments to `spawn` a guest program (`load_image`).
pub fn spawn_argv(
    loader: &[u8],
    error_port: i64,
    error_token: i64,
    handoff: &Handoff<'_>,
    args: &[Vec<u8>],
) -> Vec<Vec<u8>> {
    let mut out = vec![
        loader.to_vec(),
        b"--error-port".to_vec(),
        number(error_port),
        b"--error-token".to_vec(),
        number(error_token),
    ];
    out.extend(tail(handoff, args));
    out
}

/// The host `PATH` for a host program: each part of the guest's `PATH`
/// expanded to a host path, except those `HPATH` names (guest-only).
pub fn host_path_env(
    guest_path: &[u8],
    hpath: Option<&[u8]>,
    expand: impl Fn(&[u8]) -> Vec<u8>,
) -> Vec<u8> {
    let guest_only: Vec<&[u8]> = hpath
        .map(|h| h.split(|&b| b == b':').collect())
        .unwrap_or_default();
    let mut out = b"PATH=".to_vec();
    // The C++ loader splits with getline, which yields no empty last part.
    let mut parts: Vec<&[u8]> = guest_path.split(|&b| b == b':').collect();
    if parts.last().is_some_and(|p| p.is_empty()) {
        parts.pop();
    }
    for part in parts {
        if guest_only.contains(&part) {
            continue;
        }
        // The C++ loader tested the whole string, "PATH=" included, so its
        // first part was empty too: the current directory, for every host
        // program. Here parts are only separated.
        if out.len() > b"PATH=".len() {
            out.push(b':');
        }
        out.extend(expand(part));
    }
    out
}

/// The environment for a host program: `PATH` replaced by
/// [`host_path_env`].
pub fn host_env(
    env: &[Vec<u8>],
    hpath: Option<&[u8]>,
    expand: impl Fn(&[u8]) -> Vec<u8>,
) -> Vec<Vec<u8>> {
    env.iter()
        .map(|entry| match entry.strip_prefix(b"PATH=") {
            Some(value) => host_path_env(value, hpath, &expand),
            None => entry.clone(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(list: &[&str]) -> Vec<Vec<u8>> {
        list.iter().map(|s| s.as_bytes().to_vec()).collect()
    }

    #[test]
    fn loader_arguments() {
        let h = Handoff {
            prefix: b"/p",
            cwd: b"/boot/home",
            root: b"/",
        };
        assert_eq!(
            exec_argv(b"/l", 18, b"0,-1", &h, &v(&["ls", "-l"])),
            v(&[
                "/l",
                "--umask",
                "18",
                "--debugger",
                "0,-1",
                "--prefix",
                "/p",
                "--cwd",
                "/boot/home",
                "--root",
                "/",
                "--no-expand",
                "ls",
                "-l"
            ])
        );
        assert_eq!(
            spawn_argv(b"/l", 5, 7, &h, &v(&["x"])).get(..5),
            Some(&v(&["/l", "--error-port", "5", "--error-token", "7"])[..])
        );
    }

    #[test]
    fn host_path_drops_guest_parts() {
        let ex = |p: &[u8]| [b"/hp", p].concat();
        assert_eq!(
            host_path_env(b"/boot/bin:/SystemRoot/usr/bin:/x", Some(b"/boot/bin"), ex),
            b"PATH=/hp/SystemRoot/usr/bin:/hp/x"
        );
    }
}
