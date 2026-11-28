#ifndef __HYCLONE_PATHS_H__
#define __HYCLONE_PATHS_H__

// Host paths shared by hyclone_server and haiku_loader. Not for monika: it
// gets these paths from the server.

#include <cstdlib>
#include <string>
#include <unistd.h>

// Runtime state (socket, shared memory, log) lives in a per-user directory,
// never under the Haiku prefix: the prefix is user-chosen ($HPREFIX) and the
// runtime directory must not be. The default is /run/user/<uid>/hyclone, the
// tmpfs systemd-logind creates for each user. HYCLONE_RUNTIME_DIR overrides it
// (tests); the server checks that the directory is owned by the user, is not a
// symlink and has mode 0700 before using it.
inline std::string hyclone_runtime_dir()
{
    const char* overrideDir = getenv("HYCLONE_RUNTIME_DIR");
    if (overrideDir != NULL && overrideDir[0] == '/')
    {
        return overrideDir;
    }
    return "/run/user/" + std::to_string(getuid()) + "/hyclone";
}

#define HYCLONE_RUNTIME_SOCKET "server.sock"
#define HYCLONE_RUNTIME_SHM "shm"
#define HYCLONE_RUNTIME_LOG "server.log"

inline std::string hyclone_socket_path()
{
    return hyclone_runtime_dir() + "/" HYCLONE_RUNTIME_SOCKET;
}

#endif // __HYCLONE_PATHS_H__
