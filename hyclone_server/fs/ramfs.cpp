#include <cerrno>
#include <cstdlib>
#include <cstring>
#include <fcntl.h>
#include <sys/stat.h>
#include <unistd.h>

#include "haiku_errors.h"
#include "haiku_fs_info.h"
#include "ramfs.h"
#include "server_errno.h"
#include "server_prefix.h"

RamfsDevice::RamfsDevice(const std::filesystem::path& root,
    const std::filesystem::path& hostRoot, uint32 mountFlags)
    : HostfsDevice(root, hostRoot, mountFlags)
{
    _info.flags = 0;
    _info.block_size = 0;
    _info.io_size = 0;
    _info.total_blocks = 0;
    _info.free_blocks = 0;
    _info.total_nodes = 0;
    _info.free_nodes = 0;
    _info.device_name[0] = '\0';
    strncpy(_info.volume_name, root.filename().c_str(), sizeof(_info.volume_name) - 1);
    _info.volume_name[sizeof(_info.volume_name) - 1] = '\0';
    strncpy(_info.fsh_name, "ramfs", sizeof(_info.fsh_name));
}

status_t RamfsDevice::Mount(const std::filesystem::path& path,
    const std::filesystem::path& device, uint32 flags, const std::string& args,
    std::shared_ptr<VfsDevice>& output)
{
    (void)device;
    (void)args;

    if (gHycloneRuntimeDirFd < 0)
    {
        return B_DEVICE_NOT_FOUND;
    }

    // The runtime directory was checked at start-up: owned by this user,
    // mode 0700, not a symlink. Its "ramfs" entry must be a real directory.
    if (mkdirat(gHycloneRuntimeDirFd, "ramfs", 0700) != 0 && errno != EEXIST)
    {
        return LinuxToB(errno);
    }
    int ramfsFd = openat(gHycloneRuntimeDirFd, "ramfs", O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC);
    if (ramfsFd < 0)
    {
        return LinuxToB(errno);
    }
    close(ramfsFd);

    std::string hostRoot = gHycloneRuntimeDir + "/ramfs/XXXXXX";
    if (mkdtemp(hostRoot.data()) == NULL)
    {
        return LinuxToB(errno);
    }

    output = std::make_shared<RamfsDevice>(path, hostRoot, flags);
    return B_OK;
}
