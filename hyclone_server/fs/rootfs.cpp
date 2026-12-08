#include <cassert>
#include <cstring>
#include <iostream>
#include <system_error>

#include "rootfs.h"
#include "server_filesystem.h"

RootfsDevice::RootfsDevice(const std::filesystem::path& hostRoot, uint32 mountFlags)
    : HostfsDevice("/", hostRoot, mountFlags)
{
    // same as in Haiku.
    _info.flags = 0;
    _info.block_size = 0;
    _info.io_size = 0;
    _info.total_blocks = 0;
    _info.free_blocks = 0;
    _info.total_nodes = 0;
    _info.free_nodes = 0;
    _info.device_name[0] = '\0';
    _info.volume_name[0] = '\0';
    strncpy(_info.fsh_name, "rootfs", sizeof(_info.fsh_name));

    // The links the system's kernel creates in its root file system at boot
    // (sPredefinedLinks in vfs_boot.cpp), plus "lib". Programs use these
    // paths directly: launch_daemon launches its jobs as
    // "/system/servers/...". "etc" stays HyClone's own boot/system/etc.
    static const struct
    {
        const char* name;
        const char* target;
    } kLinks[] = {
        { "system", "boot/system" },
        { "bin", "boot/system/bin" },
        { "lib", "boot/system/lib" },
        { "etc", "boot/system/etc" },
        { "tmp", "boot/system/cache/tmp" },
        { "var", "boot/system/var" },
        { "packages", "boot/system/package-links" },
    };

    for (const auto& link : kLinks)
    {
        auto path = hostRoot / link.name;
        std::error_code error;
        auto status = std::filesystem::symlink_status(path, error);
        if (!error && std::filesystem::exists(status))
        {
            if (!std::filesystem::is_symlink(status))
            {
                // Never delete a real file or directory: an older HyClone
                // could have let a program create one here.
                std::cerr << "rootfs: keeping " << path << ", which is not a symlink" << std::endl;
                continue;
            }
            std::filesystem::remove(path, error);
        }
        std::filesystem::create_directory_symlink(link.target, path, error);
        if (error)
        {
            std::cerr << "rootfs: cannot link " << path << ": " << error.message() << std::endl;
        }
    }
}

bool RootfsDevice::_IsBlacklisted(const std::filesystem::path& hostPath) const
{
    std::string path = hostPath.lexically_normal().string();
    std::string blacklistedPrefix = (_hostRoot / ".hyclone").string();

    return path.compare(0, blacklistedPrefix.size(), blacklistedPrefix) == 0;
}

bool RootfsDevice::_IsBlacklisted(const std::filesystem::directory_entry& entry) const
{
    return _IsBlacklisted(entry.path());
}