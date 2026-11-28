#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <filesystem>
#include <iostream>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>

#include "entry_ref.h"
#include "hyclone_paths.h"
#include "servercalls.h"
#include "server_memory.h"
#include "server_peer_native.h"
#include "server_prefix.h"

// Shared memory lives in <runtime dir>/shm. The runtime directory is already a
// tmpfs (/run/user/<uid>), so the server mounts nothing: upstream mounted its
// own tmpfs over a path under the user-chosen prefix, with CAP_SYS_ADMIN.
static int sShmDirFd = -1;
static std::string sShmDir;

static bool IsValidSharedFileName(const char* name)
{
    return name[0] != '\0' && strchr(name, '/') == NULL
        && strcmp(name, ".") != 0 && strcmp(name, "..") != 0;
}

// Empties a directory without following symlinks. Takes ownership of dirFd.
static void ClearDirectory(int dirFd)
{
    DIR* dir = fdopendir(dirFd);
    if (dir == NULL)
    {
        close(dirFd);
        return;
    }
    while (struct dirent* entry = readdir(dir))
    {
        if (strcmp(entry->d_name, ".") == 0 || strcmp(entry->d_name, "..") == 0)
        {
            continue;
        }
        if (unlinkat(dirfd(dir), entry->d_name, 0) == 0 || errno != EISDIR)
        {
            continue;
        }
        int childFd = openat(dirfd(dir), entry->d_name,
            O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC);
        if (childFd >= 0)
        {
            ClearDirectory(childFd);
        }
        unlinkat(dirfd(dir), entry->d_name, AT_REMOVEDIR);
    }
    closedir(dir);
}

bool server_setup_memory()
{
    if (mkdirat(gHycloneRuntimeDirFd, HYCLONE_RUNTIME_SHM, 0700) != 0 && errno != EEXIST)
    {
        std::cerr << "Failed to create " << gHycloneRuntimeDir << "/" HYCLONE_RUNTIME_SHM ": "
            << strerror(errno) << std::endl;
        return false;
    }

    sShmDirFd = openat(gHycloneRuntimeDirFd, HYCLONE_RUNTIME_SHM,
        O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC);
    struct stat st;
    if (sShmDirFd < 0 || fstat(sShmDirFd, &st) != 0 || st.st_uid != getuid())
    {
        std::cerr << "Refusing to use " << gHycloneRuntimeDir << "/" HYCLONE_RUNTIME_SHM
            << ": not a directory owned by this user" << std::endl;
        return false;
    }
    fchmod(sShmDirFd, 0700);

    // Areas left by a previous server instance.
    int clearFd = dup(sShmDirFd);
    if (clearFd >= 0)
    {
        ClearDirectory(clearFd);
    }

    sShmDir = gHycloneRuntimeDir + "/" HYCLONE_RUNTIME_SHM;
    return true;
}

std::string server_shared_file_host_path(const std::string& name)
{
    if (!IsValidSharedFileName(name.c_str()))
    {
        return std::string();
    }
    return sShmDir + "/" + name;
}

void server_remove_shared_file(const std::string& hostPath)
{
    auto path = std::filesystem::path(hostPath);
    if (path.parent_path() != std::filesystem::path(sShmDir))
    {
        return;
    }
    auto name = path.filename().string();
    if (IsValidSharedFileName(name.c_str()))
    {
        unlinkat(sShmDirFd, name.c_str(), 0);
    }
}

intptr_t server_open_shared_file(const char* name, size_t size, bool writable)
{
    if (!IsValidSharedFileName(name))
    {
        return -1;
    }
    int flags = (writable ? O_RDWR : O_RDONLY) | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC;
    int fd = openat(sShmDirFd, name, flags, 0600);
    if (fd < 0)
    {
        return -1;
    }
    if (writable && ftruncate(fd, size) != 0)
    {
        close(fd);
        return -1;
    }
    return fd;
}

intptr_t server_clone_shared_file(const char* name, const char* path, bool writable)
{
    if (!IsValidSharedFileName(name))
    {
        return -1;
    }

    int source = open(path, O_RDONLY | O_CLOEXEC);
    if (source < 0)
    {
        return -1;
    }
    // The copy needs a writable descriptor; a read-only one is reopened below.
    int fd = openat(sShmDirFd, name, O_RDWR | O_CREAT | O_TRUNC | O_NOFOLLOW | O_CLOEXEC, 0600);
    if (fd < 0)
    {
        close(source);
        return -1;
    }

    char buffer[65536];
    ssize_t count;
    while ((count = read(source, buffer, sizeof(buffer))) > 0)
    {
        for (ssize_t done = 0; done < count; )
        {
            ssize_t written = write(fd, buffer + done, count - done);
            if (written < 0)
            {
                close(source);
                close(fd);
                unlinkat(sShmDirFd, name, 0);
                return -1;
            }
            done += written;
        }
    }
    close(source);
    if (count < 0)
    {
        close(fd);
        unlinkat(sShmDirFd, name, 0);
        return -1;
    }

    if (!writable)
    {
        close(fd);
        fd = openat(sShmDirFd, name, O_RDONLY | O_NOFOLLOW | O_CLOEXEC);
    }
    return fd;
}

intptr_t server_open_file(const char* name, bool writable)
{
    int fd = writable ?
        open(name, O_RDWR) :
        open(name, O_RDONLY);
    if (fd < 0)
    {
        return -1;
    }
    return fd;
}

bool server_resize_shared_file(intptr_t handle, size_t size)
{
    return ftruncate((int)handle, size) == 0;
}

void server_close_file(intptr_t handle)
{
    close((int)handle);
}

intptr_t server_acquire_process_file_handle(int pid, intptr_t handle, bool writable)
{
    // Only for an authenticated, live process. Reopening through /proc keeps
    // the upstream semantics (a read-only descriptor may be reopened writable
    // if the file allows it); the second check makes sure the descriptor that
    // was opened belonged to that process and not to one that reused its PID.
    auto process = server_process_handle(pid);
    if (!process)
    {
        return -1;
    }
    auto path = std::filesystem::path("/proc") / std::to_string(pid) / "fd" / std::to_string((int)handle);
    int fd = open(path.c_str(), (writable ? O_RDWR : O_RDONLY) | O_CLOEXEC);
    if (fd < 0)
    {
        return -1;
    }
    if (!process->IsAlive())
    {
        close(fd);
        return -1;
    }
    return fd;
}

bool server_get_entry_ref(intptr_t handle, EntryRef& ref)
{
    struct stat st;
    if (fstat((int)handle, &st) != 0)
    {
        return false;
    }
    ref = EntryRef(st.st_dev, st.st_ino);
    return true;
}

void* server_map_memory(intptr_t handle, size_t size, size_t offset, bool writable)
{
    int prot = writable ? (PROT_READ | PROT_WRITE) : PROT_READ;
    void* result = mmap((void*)handle, size, prot, MAP_SHARED, (int)handle, offset);
    if (result == MAP_FAILED)
    {
        return NULL;
    }
    return result;
}

void* server_resize_memory(void* address, size_t size, size_t newSize)
{
    return mremap(address, size, newSize, MREMAP_MAYMOVE);
}

void server_unmap_memory(void* address, size_t size)
{
    munmap(address, size);
}

size_t server_get_page_size()
{
    static size_t pageSize = sysconf(_SC_PAGESIZE);
    return pageSize;
}