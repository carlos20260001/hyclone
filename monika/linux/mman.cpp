#include <cstddef>
#include <cstdint>
#include <cstring>

#include <errno.h>
#include <fcntl.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/types.h>

#include "BeDefs.h"
#include "errno_conversion.h"
#include "export.h"
#include "extended_commpage.h"
#include "haiku_area.h"
#include "haiku_errors.h"
#include "linux_debug.h"
#include "linux_syscall.h"
#include "stringutils.h"

#ifdef B_HAIKU_64_BIT
const addr_t kMaxRandomize = 0x8000000000ul;
#else
const addr_t kMaxRandomize = 0x800000ul;
#endif
// The bottom of the user space where the kernel looks for room for an
// address that is not given (USER_BASE_ANY, arch/x86/arch_kernel.h).
const addr_t kUserBaseAny = 0x100000;

// What set_area_protection takes (vm/vm.cpp:_user_set_area_protection:
// B_USER_PROTECTION and B_CLONEABLE_AREA), and the kernel's write access,
// which vm/vm.cpp:fix_protection adds to a writable area's protection
// (KernelExport.h).
const uint32 kSettableProtection = B_READ_AREA | B_WRITE_AREA | B_EXECUTE_AREA
    | B_STACK_AREA | B_CLONEABLE_AREA;
const uint32 kKernelWriteArea = 1 << 5;

#define HAIKU_MS_ASYNC      0x01
#define HAIKU_MS_SYNC       0x02
#define HAIKU_MS_INVALIDATE 0x04

// headers/posix/sys/mman.h
#define HAIKU_MADV_NORMAL       1
#define HAIKU_MADV_SEQUENTIAL   2
#define HAIKU_MADV_RANDOM       3
#define HAIKU_MADV_WILLNEED     4
#define HAIKU_MADV_DONTNEED     5
#define HAIKU_MADV_FREE         6

static int ProcessMmapArgs(void* address, uint32 addressSpec, size_t& size,
    uint32& lock, uint32 protection, uint32 mapping,
    int fd, area_id sourceArea,
    void*& hintAddr, int& mmap_flags, int& mmap_prot, int& open_flags);
static int ProcessMmapResult(void* mappedAddr, uint32 addressSpec, void* hintAddr, void* baseAddr);
static int ShareArea(void* mappedAddr, size_t size, int area_id,
    int fd, off_t offset, char hostPath[PATH_MAX],
    int mmap_flags, int mmap_prot, int open_flags);
static int LockArea(void* mappedAddr, size_t size, uint32 lock);
static int ShareExistingArea(const struct haiku_area_info& info, char hostPath[PATH_MAX]);

// One run of pages with the same host protection.
struct ProtectionRun
{
    uintptr_t start;
    uintptr_t end;
    int prot;
};
// The most runs ShareExistingArea keeps for an area.
const int kMaxProtectionRuns = 256;
static int HostProtections(uintptr_t address, size_t size,
    ProtectionRun* runs, int maxRuns);

class MmanLock
{
public:
    MmanLock()
    {
        GET_HOSTCALLS()->lock_reserved_range_data();
    }

    ~MmanLock()
    {
        GET_HOSTCALLS()->unlock_reserved_range_data();
    }
};

extern "C"
{

int32_t _moni_create_area(const char *name, void **address,
    uint32_t addressSpec, size_t size,
    uint32_t lock, uint32_t protection)
{
    long result;

    void* baseAddr = *address;
    void* hintAddr;
    int mmap_flags, mmap_prot, open_flags;

    result = ProcessMmapArgs(baseAddr, addressSpec, size,
        lock, protection, REGION_PRIVATE_MAP,
        -1, -1,
        hintAddr, mmap_flags, mmap_prot, open_flags);

    if (result != B_OK)
    {
        return result;
    }

    MmanLock mmanLock;

    if (addressSpec == B_EXACT_ADDRESS && GET_HOSTCALLS()->is_in_reserved_range(hintAddr, size))
    {
        if (GET_HOSTCALLS()->reserved_range_longest_mappable_from(hintAddr, size) < size)
        {
            return B_NO_MEMORY;
        }

        // Safe to call MAP_FIXED in this case.
        result = LINUX_SYSCALL6(__NR_mmap, hintAddr, size, mmap_prot, mmap_flags | MAP_FIXED, -1, 0);
        if (result < 0)
        {
            return LinuxToB(-result);
        }

        result = (long)hintAddr;

        GET_HOSTCALLS()->map_reserved_range(hintAddr, size);
    }
    else
    {
        result = LINUX_SYSCALL6(__NR_mmap, hintAddr, size, mmap_prot, mmap_flags, -1, 0);
        if (result < 0)
        {
            return LinuxToB(-result);
        }
    }

    void* mappedAddr = (void*)result;
    result = ProcessMmapResult(mappedAddr, addressSpec, hintAddr, baseAddr);

    if (result != B_OK)
    {
        LINUX_SYSCALL2(__NR_munmap, mappedAddr, size);
        return result;
    }

    struct haiku_area_info info;

    strlcpy(info.name, name, sizeof(info.name));
    info.size = size;
    info.lock = lock;
    info.protection = protection;
    info.address = mappedAddr;
    info.ram_size = 0;
    info.copy_count = 0;
    info.in_count = 0;
    info.out_count = 0;

    int areaId = GET_SERVERCALLS()->register_area(&info, REGION_PRIVATE_MAP);

    if (areaId < 0)
    {
        LINUX_SYSCALL2(__NR_munmap, mappedAddr, size);
        // This is actually an error code returned by the server.
        return areaId;
    }

    if (protection & B_CLONEABLE_AREA)
    {
        char hostPath[PATH_MAX];
        result = ShareArea(mappedAddr, size, areaId,
            -1, 0, hostPath,
            mmap_flags, mmap_prot, open_flags);

        if (result != B_OK)
        {
            GET_SERVERCALLS()->unregister_area(areaId);
            LINUX_SYSCALL2(__NR_munmap, mappedAddr, size);
            return result;
        }
    }

    result = LockArea(mappedAddr, size, lock);

    if (result != B_OK)
    {
        GET_SERVERCALLS()->unregister_area(areaId);
        LINUX_SYSCALL2(__NR_munmap, mappedAddr, size);
        return result;
    }

    *address = mappedAddr;
    return areaId;
}

area_id MONIKA_EXPORT _moni_clone_area(const char *name, void **address,
    uint32 addressSpec, uint32 protection, area_id sourceArea)
{
    void* baseAddr = *address;
    void* hintAddr;
    size_t size;
    uint32 lock;
    int mmap_flags, mmap_prot, open_flags;

    // The system's kernel lets a team clone any of its own areas, and
    // another team's only when it is B_CLONEABLE_AREA (vm/vm.cpp:
    // vm_clone_area, B_NOT_ALLOWED otherwise); it then marks the source
    // B_SHARED_AREA. Here an area is shared when it is backed by a file the
    // server made: one of the caller's own areas that is not yet is moved
    // onto such a file first, keeping its contents.
    struct haiku_area_info sourceInfo;
    long status = GET_SERVERCALLS()->get_area_info(sourceArea, &sourceInfo);
    if (status != B_OK)
    {
        return status;
    }
    bool ownArea = sourceInfo.team == LINUX_SYSCALL0(__NR_getpid);
    if (!ownArea && !(sourceInfo.protection & B_CLONEABLE_AREA))
    {
        return B_NOT_ALLOWED;
    }
    // Another team's area that is not writable gives no writable clone
    // (vm/vm.cpp:vm_clone_area takes B_WRITE_AREA out of the protection it
    // allows). An area whose pages have their own protections has no
    // access bits of its own (allocate_area_page_protections), so it is
    // not writable here either.
    if (!ownArea && (protection & B_WRITE_AREA)
        && !(sourceInfo.protection & (B_WRITE_AREA | kKernelWriteArea)))
    {
        return B_NOT_ALLOWED;
    }

    char hostPath[PATH_MAX];
    status = GET_SERVERCALLS()->get_shared_area_path(sourceArea, hostPath, sizeof(hostPath));
    if (status == B_BAD_VALUE && ownArea)
    {
        status = ShareExistingArea(sourceInfo, hostPath);
    }
    if (status != B_OK)
    {
        return status;
    }

    status = ProcessMmapArgs(baseAddr, addressSpec, size,
        lock, protection, REGION_PRIVATE_MAP,
        0, sourceArea,
        hintAddr, mmap_flags, mmap_prot, open_flags);

    mmap_flags |= MAP_SHARED;
    mmap_flags &= ~MAP_PRIVATE;

    int fd = LINUX_SYSCALL4(__NR_openat, AT_FDCWD, hostPath, open_flags, 0);
    if (fd < 0)
    {
        return LinuxToB(-fd);
    }

    LINUX_SYSCALL1(__NR_fsync, fd);

    if (status != B_OK)
    {
        LINUX_SYSCALL1(__NR_close, fd);
        return status;
    }

    bool isExactAddress = addressSpec == B_EXACT_ADDRESS || addressSpec == B_CLONE_ADDRESS;
    if (isExactAddress && GET_HOSTCALLS()->is_in_reserved_range(hintAddr, size))
    {
        if (GET_HOSTCALLS()->reserved_range_longest_mappable_from(hintAddr, size) < size)
        {
            return B_NO_MEMORY;
        }

        // Safe to call MAP_FIXED in this case.
        status = LINUX_SYSCALL6(__NR_mmap, hintAddr, size, mmap_prot, mmap_flags | MAP_FIXED, fd, 0);
        if (status < 0)
        {
            LINUX_SYSCALL1(__NR_close, fd);
            return LinuxToB(-status);
        }

        status = (long)hintAddr;

        GET_HOSTCALLS()->map_reserved_range(hintAddr, size);
    }
    else
    {
        status = LINUX_SYSCALL6(__NR_mmap, hintAddr, size, mmap_prot, mmap_flags, fd, 0);
    }

    if (status < 0)
    {
        LINUX_SYSCALL1(__NR_close, fd);
        return LinuxToB(-status);
    }

    void* mappedAddr = (void*)status;
    status = ProcessMmapResult(mappedAddr, addressSpec, hintAddr, baseAddr);

    if (status != B_OK)
    {
        LINUX_SYSCALL2(__NR_munmap, mappedAddr, size);
        LINUX_SYSCALL1(__NR_close, fd);
        return status;
    }

    struct haiku_area_info info;

    strlcpy(info.name, name, sizeof(info.name));
    info.size = size;
    info.lock = lock;
    info.protection = protection;
    info.address = mappedAddr;
    info.ram_size = 0;
    info.copy_count = 0;
    info.in_count = 0;
    info.out_count = 0;

    int areaId = GET_SERVERCALLS()->register_area(&info, REGION_PRIVATE_MAP);

    if (areaId < 0)
    {
        LINUX_SYSCALL2(__NR_munmap, mappedAddr, size);
        LINUX_SYSCALL1(__NR_close, fd);
        // This is actually an error code returned by the server.
        return areaId;
    }

    if (protection & B_CLONEABLE_AREA)
    {
        status = ShareArea(mappedAddr, size, areaId,
            fd, 0, hostPath,
            mmap_flags, mmap_prot, open_flags);

        if (status != B_OK)
        {
            GET_SERVERCALLS()->unregister_area(areaId);
            LINUX_SYSCALL2(__NR_munmap, mappedAddr, info.size);
            LINUX_SYSCALL1(__NR_close, fd);
            return status;
        }
    }

    LINUX_SYSCALL1(__NR_close, fd);

    status = LockArea(mappedAddr, size, lock);

    if (status != B_OK)
    {
        GET_SERVERCALLS()->unregister_area(areaId);
        LINUX_SYSCALL2(__NR_munmap, mappedAddr, info.size);
        return LinuxToB(-status);
    }

    *address = mappedAddr;
    return areaId;
}

int _moni_delete_area(int area)
{
    CHECK_COMMPAGE();

    struct haiku_area_info info;
    long status = GET_SERVERCALLS()->get_area_info(area, &info);

    if (status != B_OK)
    {
        return status;
    }

    MmanLock mmanLock;

    // An area is never part of a reservation (it took its space out when it
    // was created), and its space is free once it is deleted: the system's
    // kernel removes the area only (vm/vm.cpp:delete_area). The server
    // forgets the area before its pages go, so nothing it writes into the
    // area for another team (the profiler's samples, write_debugger_area)
    // can land in memory mapped there afterwards.
    GET_SERVERCALLS()->unregister_area(area);
    status = LINUX_SYSCALL2(__NR_munmap, info.address, info.size);

    if (status < 0)
    {
        return LinuxToB(-status);
    }

    return B_OK;
}

area_id _moni_transfer_area(area_id area, void **_address,
    uint32 addressSpec, team_id target)
{
    struct haiku_area_info info;
    long status = GET_SERVERCALLS()->get_area_info(area, &info);

    if (status != B_OK)
    {
        return status;
    }

    area_id transferredArea = area;

    if (!(info.protection & B_CLONEABLE_AREA))
    {
        void* address = NULL;
        status = _moni_create_area(info.name, &address,
            B_ANY_ADDRESS, info.size, B_NO_LOCK,
            info.protection | B_CLONEABLE_AREA | B_WRITE_AREA);

        if (status < 0)
        {
            return status;
        }

        memcpy(address, info.address, info.size);
        transferredArea = status;
    }
    else
    {
        LINUX_SYSCALL2(__NR_msync, info.address, info.size);
    }

    status = GET_SERVERCALLS()->transfer_area(transferredArea, _address, addressSpec, area, target);

    if (transferredArea != area)
    {
        _moni_delete_area(transferredArea);
    }

    if (status != B_OK)
    {
        return status;
    }

    _moni_delete_area(area);

    return status;
}

int MONIKA_EXPORT _moni_set_area_protection(int area, uint32_t newProtection)
{
    CHECK_COMMPAGE();

    // Refused before the pages change, as the server refuses it
    // (vm/vm.cpp:_user_set_area_protection).
    if (newProtection & ~kSettableProtection)
    {
        return B_BAD_VALUE;
    }

    struct haiku_area_info info;
    long status = GET_SERVERCALLS()->get_area_info(area, &info);

    if (status != B_OK)
    {
        return status;
    }

    int mmap_prot = 0;
    if (newProtection & B_READ_AREA)
        mmap_prot |= PROT_READ;
    if (newProtection & B_WRITE_AREA)
        mmap_prot |= PROT_WRITE;
    if (newProtection & B_EXECUTE_AREA)
        mmap_prot |= PROT_EXEC;
    if (newProtection & B_STACK_AREA)
        mmap_prot |= PROT_READ | PROT_WRITE | PROT_GROWSDOWN;

    status = LINUX_SYSCALL3(__NR_mprotect, info.address, info.size, mmap_prot);

    if (status < 0)
    {
        return LinuxToB(-status);
    }

    status = GET_SERVERCALLS()->set_area_protection(area, newProtection);

    return status;
}

status_t _moni_set_memory_protection(void *address, size_t size, uint32 protection)
{
    int mprotect_prot = 0;
    if (protection & B_READ_AREA)
        mprotect_prot |= PROT_READ;
    if (protection & B_WRITE_AREA)
        mprotect_prot |= PROT_WRITE;
    if (protection & B_EXECUTE_AREA)
        mprotect_prot |= PROT_EXEC;

    if (size == 0)
    {
        return HAIKU_POSIX_EINVAL;
    }

    {
        // A reserved page belongs to no area, and the system's kernel
        // answers B_NO_MEMORY for a page without an area
        // (vm/vm.cpp:_user_set_memory_protection). Pages that are neither
        // reserved nor mapped fail in the host's mprotect with ENOMEM.
        MmanLock mmanLock;
        if (GET_HOSTCALLS()->collides_with_reserved_range(address, size))
        {
            // Very weird, ENOMEM for a mprotect. But that's what Haiku does.
            return HAIKU_POSIX_ENOMEM;
        }
    }

    // Proceed as normal.
    long status = GET_SERVERCALLS()->set_memory_protection(address, size, protection);

    if (status != B_OK)
    {
        return status;
    }

    status = LINUX_SYSCALL3(__NR_mprotect, address, size, mprotect_prot);

    return LinuxToB(-status);
}

// This function is undocumented, but here's the behavior
// according to some tests on a Haiku machine:
// Reserves a range of memory that hasn't been mapped
// into any area.
//
// create_area will avoid mapping into this range of memory,
// unless B_EXACT_ADDRESS is specified.
// If B_EXACT_ADDRESS is specified, if the requested range of memory
// collides with a reserved region in any way, the call will fail,
// unless the requested range of memory is completely contained in a
// reserved region.
//
// reserve_address_range will fail if the area is already mapped
// or if the range is already reserved.
//
// The reservations follow the system's kernel (vm/VMUserAddressSpace.cpp,
// kept by the loader's table): an area created inside a reservation takes
// its space out of it; resize_area grows an area into and over the
// reservations that follow it (and over free space, never over another
// area), and a shrinking area gives its tail back to the reservation right
// after it, at most down to that reservation's first base.
//
// unreserve_address_range removes only the whole reservations inside the
// range and never unmaps an area (vm/vm.cpp:vm_unreserve_address_range).
int _moni_reserve_address_range(void **address, uint32_t addressSpec, size_t size)
{
    // The function requires hostcalls.
    CHECK_COMMPAGE();

    long result;
    void* hintAddr = *address;
    void* baseAddr = hintAddr;
    int mmap_flags = MAP_PRIVATE | MAP_ANON;
    int mmap_prot = PROT_NONE;

    switch (addressSpec)
    {
        case B_ANY_KERNEL_ADDRESS:
            return B_BAD_VALUE;
        case B_ANY_ADDRESS:
            hintAddr = NULL;
        break;
        case B_RANDOMIZED_ANY_ADDRESS:
        {
            // The system's kernel puts a randomized reservation at a random
            // offset (below kMaxRandomize) into the first hole from the
            // bottom of the user space (vm/VMUserAddressSpace.cpp:
            // _InsertAreaSlot, _RandomizeAddress), so the pages around it
            // are almost always free; the host would place it next to the
            // last mapping it made. The random address is only a hint: the
            // host places the range elsewhere when it is taken.
            addr_t randnum;
            hintAddr = NULL;
            if (LINUX_SYSCALL3(__NR_getrandom, &randnum, sizeof(addr_t), 0) == sizeof(addr_t))
            {
                hintAddr = (void*)((kUserBaseAny + randnum % kMaxRandomize) & ~(addr_t)(B_PAGE_SIZE - 1));
            }
        }
        break;
        case B_EXACT_ADDRESS:
        {
            // Never over memory that is in use: MAP_FIXED would replace an
            // area or another reservation there. The system's kernel refuses
            // an exact range that overlaps anything with B_BAD_VALUE
            // (vm/VMUserAddressSpace.cpp:_InsertAreaSlot).
            MmanLock mmanLock;
            if (GET_HOSTCALLS()->collides_with_reserved_range(hintAddr, size))
            {
                return B_BAD_VALUE;
            }
            mmap_flags |= MAP_FIXED_NOREPLACE;
        }
        break;
        case B_RANDOMIZED_BASE_ADDRESS:
        {
            addr_t randnum;
            result = LINUX_SYSCALL3(__NR_getrandom, &randnum, sizeof(addr_t), 0);
            if (result < 0)
            {
                return LinuxToB(-result);
            }
            randnum %= kMaxRandomize;
            hintAddr = (void*)((addr_t)hintAddr + randnum);
        }
        break;
    }

    // A mmap would do the job.
    result = LINUX_SYSCALL6(__NR_mmap, hintAddr, size, mmap_prot, mmap_flags, -1, 0);
    if (result == -EEXIST && addressSpec == B_EXACT_ADDRESS)
    {
        return B_BAD_VALUE;
    }
    if (result < 0)
    {
        return LinuxToB(-result);
    }

    switch (addressSpec)
    {
        case B_BASE_ADDRESS:
        case B_RANDOMIZED_BASE_ADDRESS:
            if (result < (long)baseAddr)
            {
                // Success, but not greater than base.
                LINUX_SYSCALL2(__NR_munmap, result, size);
                return HAIKU_POSIX_ENOMEM;
            }
        break;
        case B_EXACT_ADDRESS:
            if (result != (long)hintAddr)
            {
                // Success, but not at the address requested.
                LINUX_SYSCALL2(__NR_munmap, result, size);
                return HAIKU_POSIX_ENOMEM;
            }
    }

    *address = (void *)result;

    MmanLock mmanLock;

    GET_HOSTCALLS()->register_reserved_range(*address, size);

    return B_OK;
}

int _moni_unreserve_address_range(void* address, size_t size)
{
    // The function requires hostcalls.
    CHECK_COMMPAGE();

    MmanLock mmanLock;

    // Only the reservations that lie wholly inside the range go; areas and
    // reservations the range covers in part stay, and the call succeeds
    // whatever it finds (vm/VMUserAddressSpace.cpp:UnreserveAddressRange).
    char* beginAddress = (char*)address;
    char* endAddress = beginAddress + size;
    if (endAddress < beginAddress)
    {
        endAddress = (char*)UINTPTR_MAX;
    }

    char* currentAddress = beginAddress;
    while (currentAddress < endAddress)
    {
        char* nextReservedAddress;
        size_t nextReservedAddressSize = GET_HOSTCALLS()->next_reserved_range(currentAddress, (void**)&nextReservedAddress);
        if (nextReservedAddressSize == 0 || nextReservedAddress >= endAddress)
        {
            break;
        }

        char* nextReservedAddressEnd = nextReservedAddress + nextReservedAddressSize;
        if (nextReservedAddress >= beginAddress && nextReservedAddressEnd <= endAddress)
        {
            LINUX_SYSCALL2(__NR_munmap, nextReservedAddress, nextReservedAddressSize);
        }
        currentAddress = nextReservedAddressEnd;
    }

    GET_HOSTCALLS()->unregister_reserved_range(address, size);

    return B_OK;
}

int _moni_unmap_memory(void *address, size_t size)
{
    MmanLock mmanLock;

    char* beginAddress = (char*)address;
    char* endAddress = beginAddress + size;

    char* currentAddress = beginAddress;

    if (size == 0)
    {
        return HAIKU_POSIX_EINVAL;
    }

    // Better do this in the server, where all area info is kept; first, so
    // that nothing the server writes into an area (write_debugger_area)
    // lands in the range after it is unmapped.
    GET_SERVERCALLS()->unmap_memory(beginAddress, size);

    // Do the actual unmapping.
    while (currentAddress < endAddress)
    {
        char* nextReservedAddress;
        size_t nextReservedAddressSize = GET_HOSTCALLS()->next_reserved_range(currentAddress, (void**)&nextReservedAddress);

        if (nextReservedAddressSize != 0)
        {
            if (nextReservedAddress >= endAddress)
            {
                nextReservedAddress = endAddress;
                nextReservedAddressSize = 0;
            }

            if (nextReservedAddress + nextReservedAddressSize > endAddress)
            {
                nextReservedAddressSize = endAddress - nextReservedAddress;
            }
        }
        else
        {
            nextReservedAddress = endAddress;
            nextReservedAddressSize = 0;
        }

        // Unmap non-reserved addresses.
        if (currentAddress < nextReservedAddress)
        {
            LINUX_SYSCALL2(__NR_munmap, currentAddress, nextReservedAddress - currentAddress);
            currentAddress = nextReservedAddress;
        }

        // Ignore reserved addresses before currentAddress
        if (nextReservedAddress < currentAddress)
        {
            nextReservedAddressSize -= currentAddress - nextReservedAddress;
            nextReservedAddress = currentAddress;
        }

        // Leave reserved addresses alone: they hold no area, and unmapping
        // a range removes areas only (vm/vm.cpp:vm_unmap_address_range).
        if (nextReservedAddressSize != 0)
        {
            currentAddress = nextReservedAddress + nextReservedAddressSize;
        }
    }

    return B_OK;
}

int _moni_map_file(const char *name, void **address,
    uint32_t addressSpec, size_t size, uint32_t protection,
    uint32_t mapping, bool unmapAddressRange, int fd,
    off_t offset)
{
    void* baseAddr = *address;
    uint32 lock = 0;
    void* hintAddr;
    int mmap_flags, mmap_prot, open_flags;

    long result = ProcessMmapArgs(*address, addressSpec, size,
        lock, protection, mapping,
        fd, -1,
        hintAddr, mmap_flags, mmap_prot, open_flags);

    if (result != B_OK)
    {
        return result;
    }

    // A mapping that is not private must lie within the file, as in the
    // system's kernel (vm/vm.cpp:_vm_map_file: B_BAD_VALUE when the range
    // ends past the page-aligned end of the file's cache). The host would
    // map it and fault on access instead.
    if (mapping != REGION_PRIVATE_MAP && fd >= 0)
    {
        struct stat fileStat;
        long statStatus = LINUX_SYSCALL2(__NR_fstat, fd, &fileStat);
        if (statStatus == 0 && S_ISREG(fileStat.st_mode))
        {
            off_t fileEnd = (fileStat.st_size + B_PAGE_SIZE - 1) & ~((off_t)B_PAGE_SIZE - 1);
            if (offset < 0 || fileEnd < offset || (off_t)size > fileEnd - offset)
            {
                return B_BAD_VALUE;
            }
        }
    }

    if (addressSpec != B_EXACT_ADDRESS)
    {
        unmapAddressRange = false;
    }

    MmanLock mmanLock;

    // These two variables are only valid when they are needed:
    // when unmapAddressRange is true, or when addressSpec is B_EXACT_ADDRESS.
    bool collidesWithReservedRange = false;
    bool isInReservedRange = false;

    if (addressSpec == B_EXACT_ADDRESS)
    {
        collidesWithReservedRange = GET_HOSTCALLS()->collides_with_reserved_range(hintAddr, size);
        isInReservedRange = GET_HOSTCALLS()->is_in_reserved_range(hintAddr, size);

        if (collidesWithReservedRange && !isInReservedRange)
        {
            // The address range is not reserved, but it collides with a reserved range.
            // We can't unmap the address range, neither can we map it to a new file.
            return B_BAD_VALUE;
        }
    }

    if (unmapAddressRange)
    {
        // Attempt to unmap the address range first.

        // _moni_unmap_memory also acquires a lock.
        GET_HOSTCALLS()->unlock_reserved_range_data();
        result = _moni_unmap_memory(*address, size);
        GET_HOSTCALLS()->lock_reserved_range_data();
        if (result != B_OK)
        {
            return result;
        }
    }

    if (addressSpec == B_EXACT_ADDRESS && isInReservedRange)
    {
        if (GET_HOSTCALLS()->reserved_range_longest_mappable_from(hintAddr, size) < size)
        {
            return B_BAD_VALUE;
        }

        result = LINUX_SYSCALL6(__NR_mmap, hintAddr, size, mmap_prot, mmap_flags | MAP_FIXED, fd, offset);
        if (result < 0)
        {
            return LinuxToB(-result);
        }

        GET_HOSTCALLS()->map_reserved_range(hintAddr, size);
    }
    // As for B_EXACT_ADDRESS and the mapped area collides with an existing
    // reserved area, this scenario cannot happen, as the code above has
    // already handled this case.
    else
    {
        result = LINUX_SYSCALL6(__NR_mmap, hintAddr, size, mmap_prot, mmap_flags, fd, offset);
        if (result < 0)
        {
            return LinuxToB(-result);
        }
    }

    void* mappedAddr = (void*)result;
    result = ProcessMmapResult(mappedAddr, addressSpec, hintAddr, baseAddr);

    if (result != B_OK)
    {
        LINUX_SYSCALL2(__NR_munmap, mappedAddr, size);
        return result;
    }

    struct haiku_area_info info;

    strlcpy(info.name, name, sizeof(info.name));
    info.size = size;
    info.lock = 0;
    info.protection = protection;
    info.address = mappedAddr;
    info.ram_size = 0;
    info.copy_count = 0;
    info.in_count = 0;
    info.out_count = 0;

    // TODO: What happens when B_EXACT_ADDRESS is specified and
    // the mapped area collides with an existing one?
    int areaId = GET_SERVERCALLS()->register_area(&info, mapping);

    if (areaId < 0)
    {
        LINUX_SYSCALL2(__NR_munmap, mappedAddr, size);
        return areaId;
    }

    if (protection & B_CLONEABLE_AREA || mapping == REGION_NO_PRIVATE_MAP)
    {
        char hostPath[PATH_MAX];
        result = ShareArea(mappedAddr, size, areaId,
            fd, offset, hostPath,
            mmap_flags, mmap_prot, open_flags);

        if (result != B_OK)
        {
            GET_SERVERCALLS()->unregister_area(areaId);
            LINUX_SYSCALL2(__NR_munmap, mappedAddr, size);
            return result;
        }
    }

    *address = mappedAddr;
    return areaId;
}

// Calls `action` for each part of [begin, end) that is reserved.
static void ForEachReservedPart(char* begin, char* end, void (*action)(char* part, size_t partSize))
{
    char* currentAddress = begin;
    while (currentAddress < end)
    {
        char* nextReservedAddress;
        size_t nextReservedAddressSize = GET_HOSTCALLS()->next_reserved_range(currentAddress, (void**)&nextReservedAddress);
        if (nextReservedAddressSize == 0 || nextReservedAddress >= end)
        {
            break;
        }

        char* partBegin = nextReservedAddress < currentAddress ? currentAddress : nextReservedAddress;
        char* partEnd = nextReservedAddress + nextReservedAddressSize;
        if (partEnd > end)
        {
            partEnd = end;
        }
        action(partBegin, (size_t)(partEnd - partBegin));
        currentAddress = partEnd;
    }
}

// As the system's kernel (vm/vm.cpp:vm_resize_area,
// vm/VMUserAddressSpace.cpp:CanResizeArea, ResizeArea): a growing area takes
// the space of the reservations that follow it, and free space, but never
// another area's; a shrinking one gives its tail back to the reservation
// right after it (at most down to that reservation's first base), and the
// rest of the tail is free.
int _moni_resize_area(int32_t area, size_t newSize)
{
    struct haiku_area_info info;
    long status = GET_SERVERCALLS()->get_area_info(area, &info);

    if (status != B_OK)
    {
        return status;
    }

    MmanLock mmanLock;

    if (newSize == info.size)
    {
        return B_OK;
    }

    status = GET_SERVERCALLS()->resize_area(area, newSize);
    if (status != B_OK)
    {
        return status;
    }

    char* tail = (char*)info.address + (newSize < info.size ? newSize : info.size);
    size_t tailSize = newSize < info.size ? info.size - newSize : newSize - info.size;

    if (newSize < info.size)
    {
        // Hold the whole tail PROT_NONE first, so that no part of it is
        // ever free while the table changes, then free what no reservation
        // takes back.
        status = LINUX_SYSCALL6(__NR_mmap, tail, tailSize, PROT_NONE,
            MAP_FIXED | MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
        if (status < 0)
        {
            GET_SERVERCALLS()->resize_area(area, info.size);
            return LinuxToB(-status);
        }

        GET_HOSTCALLS()->unmap_reserved_range(tail, tailSize);

        char* reservedBegin = tail + tailSize;
        char* nextReservedAddress;
        size_t nextReservedAddressSize = GET_HOSTCALLS()->next_reserved_range(tail, (void**)&nextReservedAddress);
        if (nextReservedAddressSize != 0 && nextReservedAddress < reservedBegin)
        {
            reservedBegin = nextReservedAddress < tail ? tail : nextReservedAddress;
        }

        if (reservedBegin > tail)
        {
            LINUX_SYSCALL2(__NR_munmap, tail, reservedBegin - tail);
        }
    }
    else
    {
        // The reservations' placeholders in the way are unmapped for the
        // area's mapping to grow over them; anything else there (another
        // area, or a host mapping) makes mremap fail, as CanResizeArea
        // fails over another area.
        char* tailEnd = tail + tailSize;
        if (tailEnd < tail)
        {
            GET_SERVERCALLS()->resize_area(area, info.size);
            return B_ERROR;
        }

        ForEachReservedPart(tail, tailEnd, [](char* part, size_t partSize)
        {
            LINUX_SYSCALL2(__NR_munmap, part, partSize);
        });

        status = LINUX_SYSCALL3(__NR_mremap, info.address, info.size, newSize);

        if (status < 0)
        {
            // Put the placeholders back. One that cannot come back (the
            // space was taken meanwhile) is no longer reserved.
            ForEachReservedPart(tail, tailEnd, [](char* part, size_t partSize)
            {
                long restored = LINUX_SYSCALL6(__NR_mmap, part, partSize, PROT_NONE,
                    MAP_FIXED_NOREPLACE | MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
                if (restored < 0 || (char*)restored != part)
                {
                    if (restored >= 0)
                    {
                        LINUX_SYSCALL2(__NR_munmap, restored, partSize);
                    }
                    GET_HOSTCALLS()->map_reserved_range(part, partSize);
                }
            });
            GET_SERVERCALLS()->resize_area(area, info.size);
            // The kernel's answer when the area cannot grow there
            // (vm_resize_area: CanResizeArea fails with B_ERROR).
            return status == -ENOMEM ? B_ERROR : LinuxToB(-status);
        }

        GET_HOSTCALLS()->map_reserved_range(tail, tailSize);
    }

    return B_OK;
}

area_id _moni_area_for(void *address)
{
    return GET_SERVERCALLS()->area_for(address);
}

// The pages of [address, address + size) that are in memory, in bytes, as
// the system's kernel reports an area's ram_size (vm/vm.cpp:fill_area_info:
// the pages its cache holds). Only the caller's own memory can be asked.
static uint32 ResidentSize(void* address, size_t size)
{
    unsigned char pages[256];
    uint64 resident = 0;
    for (size_t done = 0; done < size; )
    {
        size_t chunk = size - done;
        if (chunk > sizeof(pages) * B_PAGE_SIZE)
        {
            chunk = sizeof(pages) * B_PAGE_SIZE;
        }
        if (LINUX_SYSCALL3(__NR_mincore, (char*)address + done, chunk, pages) < 0)
        {
            return 0;
        }
        size_t count = (chunk + B_PAGE_SIZE - 1) / B_PAGE_SIZE;
        for (size_t i = 0; i < count; ++i)
        {
            resident += pages[i] & 1;
        }
        done += chunk;
    }
    resident *= B_PAGE_SIZE;
    return resident > UINT32_MAX ? UINT32_MAX : (uint32)resident;
}

status_t _moni_get_area_info(area_id area, void* info)
{
    status_t status = GET_SERVERCALLS()->get_area_info(area, info);
    if (status == B_OK)
    {
        haiku_area_info* areaInfo = (haiku_area_info*)info;
        if (areaInfo->team == LINUX_SYSCALL0(__NR_getpid))
        {
            areaInfo->ram_size = ResidentSize(areaInfo->address, areaInfo->size);
        }
    }
    return status;
}

status_t _moni_get_next_area_info(team_id team, ssize_t *cookie, void* info)
{
    return GET_SERVERCALLS()->get_next_area_info(team, cookie, info, NULL);
}

status_t _moni_mlock(const void* address, size_t size)
{
    long status = LINUX_SYSCALL2(__NR_mlock, address, size);

    if (status < 0)
    {
        return LinuxToB(-status);
    }

    status = GET_SERVERCALLS()->set_memory_lock((void*)address, size, B_FULL_LOCK);

    if (status != B_OK)
    {
        LINUX_SYSCALL2(__NR_munlock, address, size);
        return status;
    }

    return B_OK;
}

status_t _moni_sync_memory(void* address, size_t size, int flags)
{
    int linuxFlags = 0;

    if (flags & HAIKU_MS_ASYNC)
    {
        linuxFlags |= MS_ASYNC;
    }
    if (flags & HAIKU_MS_SYNC)
    {
        linuxFlags |= MS_SYNC;
    }
    if (flags & HAIKU_MS_INVALIDATE)
    {
        linuxFlags |= MS_INVALIDATE;
    }

    long status = LINUX_SYSCALL3(__NR_msync, address, size, linuxFlags);

    if (status < 0)
    {
        return LinuxToB(-status);
    }

    return B_OK;
}

// As the system's kernel (vm/vm.cpp:_user_memory_advice): the address must be
// page aligned; MADV_NORMAL, MADV_SEQUENTIAL, MADV_RANDOM and MADV_WILLNEED
// are accepted and do nothing; MADV_DONTNEED drops the range's private pages
// (anonymous memory then reads as zeros, a private file mapping as the file;
// shared memory keeps its data), as the host's MADV_DONTNEED does;
// MADV_FREE discards anonymous pages; anything else is B_BAD_VALUE.
status_t _moni_memory_advice(void* address, size_t size, uint32 advice)
{
    if (((uintptr_t)address % B_PAGE_SIZE) != 0)
    {
        return B_BAD_VALUE;
    }

    int linuxAdvice;
    switch (advice)
    {
        case HAIKU_MADV_NORMAL:
        case HAIKU_MADV_SEQUENTIAL:
        case HAIKU_MADV_RANDOM:
        case HAIKU_MADV_WILLNEED:
            return B_OK;
        case HAIKU_MADV_DONTNEED:
            linuxAdvice = MADV_DONTNEED;
            break;
        case HAIKU_MADV_FREE:
            linuxAdvice = MADV_FREE;
            break;
        default:
            return B_BAD_VALUE;
    }

    size = (size + B_PAGE_SIZE - 1) & ~((size_t)B_PAGE_SIZE - 1);
    long status = LINUX_SYSCALL3(__NR_madvise, address, size, linuxAdvice);

    // The kernel's MADV_FREE leaves memory that is not anonymous alone
    // (discard_area_range); the host refuses it with EINVAL.
    if (status == -EINVAL && advice == HAIKU_MADV_FREE)
    {
        return B_OK;
    }

    if (status < 0)
    {
        return LinuxToB(-status);
    }

    return B_OK;
}

}

int ProcessMmapArgs(void* address, uint32 addressSpec, size_t& size,
    uint32& lock, uint32 protection, uint32 mapping,
    int fd, area_id sourceArea,
    void*& hintAddr, int& mmap_flags, int& mmap_prot, int& open_flags)
{
    struct haiku_area_info sourceInfo;

    if (sourceArea != -1)
    {
        long status = GET_SERVERCALLS()->get_area_info(sourceArea, &sourceInfo);

        if (status != B_OK)
        {
            return status;
        }

        // vm/vm.cpp:vm_clone_area: only another team's area must be
        // cloneable.
        if (!(sourceInfo.protection & B_CLONEABLE_AREA)
            && sourceInfo.team != LINUX_SYSCALL0(__NR_getpid))
        {
            return B_NOT_ALLOWED;
        }

        size = sourceInfo.size;
        lock = sourceInfo.lock;
    }

    // A clone takes its source's lock, so this is checked once that is
    // known (a clone's `lock` is not set by its caller).
    if (lock == B_CONTIGUOUS || lock == B_LOMEM)
    {
        return HAIKU_POSIX_ENOSYS;
    }

    hintAddr = address;
    mmap_flags = fd == -1 ? MAP_ANONYMOUS : 0;
    mmap_prot = 0;

    if (protection & B_READ_AREA)
        mmap_prot |= PROT_READ;
    if (protection & B_WRITE_AREA)
        mmap_prot |= PROT_WRITE;
    if (protection & B_EXECUTE_AREA)
        mmap_prot |= PROT_EXEC;
    if (protection & B_STACK_AREA)
    {
        mmap_flags |= MAP_STACK | MAP_GROWSDOWN;
        mmap_prot |= PROT_READ | PROT_WRITE | PROT_GROWSDOWN;
    }

    switch (mapping)
    {
        case REGION_NO_PRIVATE_MAP:
            mmap_flags |= MAP_SHARED;
        break;
        case REGION_PRIVATE_MAP:
            mmap_flags |= MAP_PRIVATE;
        break;
    }

    switch (addressSpec)
    {
        case B_ANY_ADDRESS:
        case B_RANDOMIZED_ANY_ADDRESS:
            hintAddr = NULL;
        break;
        case B_EXACT_ADDRESS:
            // B_EXACT_ADDRESS is NOT MAP_FIXED!
            // mmap_flags |= MAP_FIXED;
        break;
        case B_RANDOMIZED_BASE_ADDRESS:
        {
            addr_t randnum;
            long status = LINUX_SYSCALL3(__NR_getrandom, &randnum, sizeof(addr_t), 0);
            if (status < 0)
            {
                return LinuxToB(-status);
            }
            randnum %= kMaxRandomize;
            hintAddr = (void*)((addr_t)hintAddr + randnum);
        }
        break;
        case B_CLONE_ADDRESS:
        {
            if (sourceArea == -1)
            {
                return B_BAD_VALUE;
            }

            hintAddr = sourceInfo.address;
        }
        break;
    }

    open_flags = 0;
    if (protection & (B_READ_AREA | B_WRITE_AREA))
    {
        open_flags |= O_RDWR;
    }
    else if (protection & B_WRITE_AREA)
    {
        open_flags |= O_WRONLY;
    }
    else
    {
        open_flags |= O_RDONLY;
    }

    return B_OK;
}

int ProcessMmapResult(void* result, uint32 addressSpec, void* hintAddr, void* baseAddr)
{
    switch (addressSpec)
    {
        case B_BASE_ADDRESS:
        case B_RANDOMIZED_BASE_ADDRESS:
        {
            if ((uintptr_t)result < (uintptr_t)baseAddr)
            {
                return B_NO_MEMORY;
            }
        }
        break;
        case B_CLONE_ADDRESS:
        case B_EXACT_ADDRESS:
        {
            if (result != hintAddr)
            {
                return B_NO_MEMORY;
            }
        }
    }

    return B_OK;
}

int ShareArea(void* mappedAddr, size_t size, int areaId,
    int fd, off_t offset, char hostPath[PATH_MAX],
    int mmap_flags, int mmap_prot, int open_flags)
{
    long status = GET_SERVERCALLS()->share_area(areaId, fd, offset, hostPath, PATH_MAX);

    if (status != B_OK)
    {
        return status;
    }

    bool ownsFd = false;
    if (hostPath[0] != '\0')
    {
        fd = LINUX_SYSCALL4(__NR_openat, AT_FDCWD, hostPath, open_flags, 0);
        offset = 0;
        if (fd < 0)
        {
            return LinuxToB(-fd);
        }
        ownsFd = true;
    }

    mmap_flags |= MAP_SHARED | MAP_FIXED;
    mmap_flags &= ~(MAP_ANONYMOUS | MAP_PRIVATE);

    if (LINUX_SYSCALL6(__NR_mmap, mappedAddr, size, mmap_prot, mmap_flags, fd, offset) == -1)
    {
        panic("WHY CAN'T I MAP_FIXED ON A FRESHLY MAPPED AREA???");
    }

    if (ownsFd)
    {
        LINUX_SYSCALL1(__NR_close, fd);
    }

    return B_OK;
}

// The host protection of each mapping of [address, address + size), from
// /proc/self/maps, cut to the range, into `runs`: their number, or
// B_NO_MEMORY for more than `maxRuns`, or the error opening or reading the
// file. The file is read through a fixed buffer, and only the first fields
// of each line are looked at.
static int HostProtections(uintptr_t address, size_t size,
    ProtectionRun* runs, int maxRuns)
{
    uintptr_t end = address + size;
    if (end < address)
    {
        return B_BAD_VALUE;
    }
    int fd = LINUX_SYSCALL4(__NR_openat, AT_FDCWD, "/proc/self/maps", O_RDONLY | O_CLOEXEC, 0);
    if (fd < 0)
    {
        return LinuxToB(-fd);
    }

    int count = 0;
    int status = B_OK;
    char buffer[4096];
    // The current line's first fields: start, end, the permissions.
    uintptr_t fields[2] = { 0, 0 };
    int field = 0;
    int permission = 0;
    int prot = 0;
    bool valid = true;
    while (status == B_OK)
    {
        long got = LINUX_SYSCALL3(__NR_read, fd, buffer, sizeof(buffer));
        if (got == -EINTR)
        {
            continue;
        }
        if (got < 0)
        {
            status = LinuxToB(-got);
            break;
        }
        if (got == 0)
        {
            break;
        }
        for (long i = 0; i < got && status == B_OK; i++)
        {
            char c = buffer[i];
            if (c == '\n')
            {
                uintptr_t from = fields[0] > address ? fields[0] : address;
                uintptr_t to = fields[1] < end ? fields[1] : end;
                if (valid && field >= 2 && from < to)
                {
                    if (count == maxRuns)
                    {
                        status = B_NO_MEMORY;
                        break;
                    }
                    runs[count].start = from;
                    runs[count].end = to;
                    runs[count].prot = prot;
                    count++;
                }
                fields[0] = fields[1] = 0;
                field = 0;
                permission = 0;
                prot = 0;
                valid = true;
            }
            else if (field < 2)
            {
                int digit = -1;
                if (c >= '0' && c <= '9')
                    digit = c - '0';
                else if (c >= 'a' && c <= 'f')
                    digit = c - 'a' + 10;
                if (digit >= 0)
                {
                    if (fields[field] >> (sizeof(uintptr_t) * 8 - 4))
                        valid = false;
                    fields[field] = (fields[field] << 4) | digit;
                }
                else if ((c == '-' && field == 0) || (c == ' ' && field == 1))
                    field++;
                else
                    valid = false;
            }
            else if (field == 2)
            {
                if (c == ' ')
                    field++;
                else if (permission == 0 && c == 'r')
                    prot |= PROT_READ;
                else if (permission == 1 && c == 'w')
                    prot |= PROT_WRITE;
                else if (permission == 2 && c == 'x')
                    prot |= PROT_EXEC;
                permission++;
            }
        }
    }
    LINUX_SYSCALL1(__NR_close, fd);
    return status == B_OK ? count : status;
}

// Sets the host protection of each run back.
static void RestoreProtections(const ProtectionRun* runs, int count)
{
    for (int i = 0; i < count; i++)
    {
        LINUX_SYSCALL3(__NR_mprotect, runs[i].start, runs[i].end - runs[i].start, runs[i].prot);
    }
}

// Moves the caller's area `info` onto a new file the server creates, with
// its contents, so that it can be cloned; `hostPath` gets the file's path.
// Each page keeps the protection it has: an area whose pages have their
// own protections (set_memory_protection) has none of its own to give
// them (vm/vm.cpp:allocate_area_page_protections clears it), so they are
// read from the host's mappings first, and the new mapping starts with no
// access until they are set again.
int ShareExistingArea(const struct haiku_area_info& info, char hostPath[PATH_MAX])
{
    ProtectionRun runs[kMaxProtectionRuns];
    int count = HostProtections((uintptr_t)info.address, info.size, runs, kMaxProtectionRuns);
    if (count < 0)
    {
        return count;
    }

    long status = GET_SERVERCALLS()->share_area(info.area, -1, 0, hostPath, PATH_MAX);
    if (status != B_OK)
    {
        return status;
    }

    int fd = LINUX_SYSCALL4(__NR_openat, AT_FDCWD, hostPath, O_RDWR | O_CLOEXEC, 0);
    if (fd < 0)
    {
        return LinuxToB(-fd);
    }

    // The contents are read through the mapping, which must allow it.
    for (int i = 0; i < count; i++)
    {
        if (!(runs[i].prot & PROT_READ))
        {
            LINUX_SYSCALL3(__NR_mprotect, runs[i].start, runs[i].end - runs[i].start,
                runs[i].prot | PROT_READ);
        }
    }

    status = B_OK;
    for (size_t done = 0; done < info.size; )
    {
        long written = LINUX_SYSCALL4(__NR_pwrite64, fd, (char*)info.address + done,
            info.size - done, done);
        if (written == -EINTR)
        {
            continue;
        }
        if (written <= 0)
        {
            status = written < 0 ? LinuxToB(-written) : B_NO_MEMORY;
            break;
        }
        done += written;
    }

    if (status == B_OK)
    {
        long mapped = LINUX_SYSCALL6(__NR_mmap, info.address, info.size, PROT_NONE,
            MAP_SHARED | MAP_FIXED, fd, 0);
        if (mapped < 0)
        {
            status = LinuxToB(-mapped);
        }
    }

    RestoreProtections(runs, count);

    LINUX_SYSCALL1(__NR_close, fd);
    return status;
}

int LockArea(void* mappedAddr, size_t size, uint32 lock)
{
    long status;

    switch (lock)
    {
        case B_NO_LOCK:
            status = B_OK;
            break;
        case B_LAZY_LOCK:
            status = LINUX_SYSCALL3(__NR_mlock2, mappedAddr, size, MLOCK_ONFAULT);
            break;
        case B_FULL_LOCK:
            status = LINUX_SYSCALL2(__NR_mlock, mappedAddr, size);
            break;
        default:
            status = -ENOSYS;
    }

    return LinuxToB(-status);
}
