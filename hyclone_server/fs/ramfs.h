#ifndef __HYCLONE_RAMFS_H__
#define __HYCLONE_RAMFS_H__

#include "hostfs.h"

// The system's in-memory file system ("ramfs"; launch_daemon mounts one on
// /var/shared_memory for shm_open()). Each mount is a new, empty directory
// in the server's runtime directory, which is private to the user and, under
// /run/user, in memory and gone at logout.
class RamfsDevice : public HostfsDevice
{
public:
    RamfsDevice(const std::filesystem::path& root, const std::filesystem::path& hostRoot,
        uint32 mountFlags = 0);

    static status_t Mount(const std::filesystem::path& path,
        const std::filesystem::path& device, uint32 flags,
        const std::string& args, std::shared_ptr<VfsDevice>& output);
};

#endif // __HYCLONE_RAMFS_H__
