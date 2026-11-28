#include <cerrno>
#include <cstring>
#include <fcntl.h>
#include <filesystem>
#include <iostream>
#include <string>
#include <sys/stat.h>
#include <unistd.h>

#include "hyclone_paths.h"
#include "server_prefix.h"

std::string gHycloneRuntimeDir;
int gHycloneRuntimeDirFd = -1;

bool server_init_runtime_dir()
{
    auto runtimeDir = std::filesystem::path(hyclone_runtime_dir());
    auto parent = runtimeDir.parent_path();
    auto name = runtimeDir.filename();

    if (name.empty() || name == "." || name == "..")
    {
        std::cerr << "Invalid runtime directory " << runtimeDir << std::endl;
        return false;
    }

    int parentFd = open(parent.c_str(), O_RDONLY | O_DIRECTORY | O_CLOEXEC);
    if (parentFd < 0)
    {
        std::cerr << "Cannot open " << parent << ": " << strerror(errno) << std::endl;
        if (getenv("HYCLONE_RUNTIME_DIR") == NULL)
        {
            std::cerr << "Is there a login session for this user (systemd-logind "
                "creates /run/user/" << getuid() << ")?" << std::endl;
        }
        return false;
    }

    if (mkdirat(parentFd, name.c_str(), 0700) != 0 && errno != EEXIST)
    {
        std::cerr << "Cannot create " << runtimeDir << ": " << strerror(errno) << std::endl;
        close(parentFd);
        return false;
    }

    int fd = openat(parentFd, name.c_str(), O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC);
    close(parentFd);

    struct stat st;
    if (fd < 0 || fstat(fd, &st) != 0)
    {
        std::cerr << "Refusing to use " << runtimeDir
            << ": not a directory (symlinks are not followed)" << std::endl;
        if (fd >= 0)
            close(fd);
        return false;
    }
    if (st.st_uid != getuid() || (st.st_mode & 077) != 0)
    {
        std::cerr << "Refusing to use " << runtimeDir
            << ": it must be owned by uid " << getuid() << " with mode 0700" << std::endl;
        close(fd);
        return false;
    }

    gHycloneRuntimeDir = runtimeDir.string();
    gHycloneRuntimeDirFd = fd;
    return true;
}
