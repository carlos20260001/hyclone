// Must be included before signal.h
#include "haiku_signal.h"

#include <cstddef>
#include <memory.h>
#include <signal.h>
#include <sys/resource.h>
#include <wait.h>

#include "BeDefs.h"
#include "errno_conversion.h"
#include "extended_commpage.h"
#include "haiku_team.h"
#include "linux_syscall.h"
#include "signal_conversion.h"
#include "syscall_load_image.h"

/* waitpid()/waitid() options */
#define HAIKU_WNOHANG       0x01
#define HAIKU_WUNTRACED     0x02
#define HAIKU_WCONTINUED    0x04
#define HAIKU_WEXITED       0x08
#define HAIKU_WSTOPPED      0x10
#define HAIKU_WNOWAIT       0x20

enum which_process_info
{
    SESSION_ID = 1,
    GROUP_ID,
    PARENT_ID,
};

extern "C"
{

void _moni_exit_team(status_t returnValue)
{
    if (__gCommPageAddress != NULL)
    {
        auto at_exit_hook = GET_HOSTCALLS()->at_exit;
        if (at_exit_hook != NULL)
            at_exit_hook(returnValue);
    }

    LINUX_SYSCALL1(__NR_exit, returnValue);
}

void MonikaResetTimersAfterFork();

thread_id _moni_fork()
{
    CHECK_COMMPAGE();
    thread_id id = GET_HOSTCALLS()->fork();

    if (id < 0)
    {
        return LinuxToB(-id);
    }

    if (id == 0)
    {
        MonikaResetTimersAfterFork();
    }

    if (id > 0)
    {
        long status = GET_SERVERCALLS()->fork(id);
        if (status < 0)
        {
            LINUX_SYSCALL2(__NR_kill, id, SIGKILL);
            return status;
        }
    }

    return id;
}

int _moni_exec(const char *path, const char* const* flatArgs,
    size_t flatArgsSize, int32 argCount, int32 envCount, haiku_mode_t umask)
{
    CHECK_COMMPAGE();

    long status = GET_HOSTCALLS()->exec(path, flatArgs, flatArgsSize, argCount, envCount, umask);

    if (status < 0)
    {
        return LinuxToB(-status);
    }

    // Should never reach here.
    return status;
}

thread_id _moni_load_image(const char* const* flatArgs,
    size_t flatArgsSize, int32 argCount, int32 envCount,
    int32 priority, uint32 flags, port_id errorPort,
    uint32 errorToken)
{
    if (argCount < 1)
    {
        return B_BAD_VALUE;
    }

    long status = GET_HOSTCALLS()->spawn(flatArgs[0], flatArgs, flatArgsSize, argCount, envCount, priority, flags, errorPort, errorToken);

    if (status < 0)
    {
        return LinuxToB(-status);
    }

    int pid = status;

    if (flags & B_WAIT_TILL_LOADED)
    {
        status = GET_SERVERCALLS()->wait_for_app_load(pid);

        if (status < 0)
        {
            return status;
        }
    }

    return pid;
}

// Waits for a child in process group `group`. The system's kernel checks
// the group again whenever a child leaves it (team.cpp:_user_setpgid
// notifies a waiting parent, wait_for_child then answers ECHILD once no
// child of the group is left). The host checks the group only for the child
// whose state changes, and never wakes the parent for a child outside the
// group, so a blocking waitid(P_PGID) waits forever for a child that left.
// Instead: ask without waiting; while a child of the group is left, wait
// without reaping for any child's change, then ask again. A change of a
// child outside the group (one that may stay a zombie) is waited out with a
// short sleep, so it is not reported again at once.
static long WaitForGroupChild(id_t group, int linuxFlags, siginfo_t& linuxInfo,
    struct rusage* linuxUsageInfo)
{
    while (true)
    {
        memset(&linuxInfo, 0, sizeof(linuxInfo));
        long status = LINUX_SYSCALL5(__NR_waitid, P_PGID, group,
            &linuxInfo, linuxFlags | WNOHANG, linuxUsageInfo);
        if (status < 0 || linuxInfo.si_pid != 0)
        {
            return status;
        }

        siginfo_t changed;
        memset(&changed, 0, sizeof(changed));
        status = LINUX_SYSCALL5(__NR_waitid, P_ALL, 0, &changed,
            linuxFlags | WNOWAIT, NULL);
        if (status < 0)
        {
            return status;
        }

        if (changed.si_pid != 0
            && LINUX_SYSCALL1(__NR_getpgid, changed.si_pid) != (long)group)
        {
            struct timespec pause = { 0, 20 * 1000 * 1000 };
            LINUX_SYSCALL2(__NR_nanosleep, &pause, NULL);
        }
    }
}

haiku_pid_t _moni_wait_for_child(thread_id child, uint32 flags,
    haiku_siginfo_t* info, team_usage_info* usageInfo)
{
    int linuxFlags = 0;
    if (flags & HAIKU_WNOHANG)
    {
        linuxFlags |= WNOHANG;
    }
    if (flags & HAIKU_WUNTRACED)
    {
        linuxFlags |= WUNTRACED;
    }
    if (flags & HAIKU_WCONTINUED)
    {
        linuxFlags |= WCONTINUED;
    }
    if (flags & HAIKU_WEXITED)
    {
        linuxFlags |= WEXITED;
    }
    if (flags & HAIKU_WSTOPPED)
    {
        linuxFlags |= WSTOPPED;
    }
    if (flags & HAIKU_WNOWAIT)
    {
        linuxFlags |= WNOWAIT;
    }

    struct rusage linuxUsageInfo;
    siginfo_t linuxInfo;

    // Initialize this structure else it'll return crap.
    memset(&linuxInfo, 0, sizeof(linuxInfo));

    // Which children, as the system's kernel reads `child`
    // (team.cpp:wait_for_child): > 0 that child, -1 any child, 0 those in
    // the caller's process group, < -1 those in group -child.
    idtype_t idType = P_ALL;
    id_t id = 0;
    if (child > 0)
    {
        idType = P_PID;
        id = child;
    }
    else if (child == 0)
    {
        long group = LINUX_SYSCALL1(__NR_getpgid, 0);
        if (group < 0)
        {
            return LinuxToB(-group);
        }
        idType = P_PGID;
        id = group;
    }
    else if (child < -1)
    {
        idType = P_PGID;
        id = -child;
    }

    long status;
    if (idType != P_PGID || (linuxFlags & WNOHANG))
    {
        // Always pass in linuxInfo for the pid information.
        status = LINUX_SYSCALL5(__NR_waitid, idType, id,
            &linuxInfo, linuxFlags, (usageInfo == NULL) ? NULL : &linuxUsageInfo);
    }
    else
    {
        status = WaitForGroupChild(id, linuxFlags, linuxInfo,
            (usageInfo == NULL) ? NULL : &linuxUsageInfo);
    }

    if (status < 0)
    {
        return LinuxToB(-status);
    }

    if (info != NULL)
    {
        SiginfoLinuxToB(linuxInfo, *info);
    }

    if (usageInfo != NULL)
    {
        // According to https://github.com/pdziepak/Haiku/blob/9c5c5990414f9570d5271328ce67252d50dfe8a2/src/libs/bsd/wait.c#L33,
        // it looks like Haiku's struct uses microseconds for the fields.
        usageInfo->user_time = linuxUsageInfo.ru_utime.tv_sec * 1000000 + linuxUsageInfo.ru_utime.tv_usec;
        usageInfo->kernel_time = linuxUsageInfo.ru_stime.tv_sec * 1000000 + linuxUsageInfo.ru_stime.tv_usec;
    }

    // Status does not contain the child PID, but
    // is always 0 on Linux.
    return linuxInfo.si_pid;
}

status_t _moni_get_team_usage_info(team_id team, int32 who, team_usage_info *info, size_t size)
{
    if (size != sizeof(team_usage_info))
    {
        return B_BAD_VALUE;
    }

    switch (who)
    {
        case B_TEAM_USAGE_SELF:
        case B_TEAM_USAGE_CHILDREN:
            break;
        default:
            return B_BAD_VALUE;
    }

    CHECK_COMMPAGE();

    return GET_HOSTCALLS()->get_process_usage(team, who, info);
}

// The caller passes the size of its team_info: the current one, or an older,
// smaller one (before the R1 fields). As team.cpp:_user_get_team_info and
// _user_get_next_team_info do, any size up to ours is accepted (above it,
// B_BAD_VALUE, checked first), the server fills the whole struct and only
// that many bytes are copied (docs/goals/specs/S2-abi-mismatches.md). A NULL
// buffer is B_BAD_ADDRESS (IS_USER_ADDRESS); an unmapped one is not caught.
//
// The system's team_info (headers/os/kernel/OS.h): the R1 fields from 100
// on, 160 bytes in all.
static_assert(offsetof(haiku_team_info, real_uid) == 100, "team_info drift");
static_assert(sizeof(haiku_team_info) == 160, "team_info drift");

status_t _moni_get_team_info(team_id id, haiku_team_info* info, size_t size)
{
    if (size > sizeof(haiku_team_info))
    {
        return B_BAD_VALUE;
    }
    if (info == NULL)
    {
        return B_BAD_ADDRESS;
    }
    haiku_team_info full;
    status_t status = GET_SERVERCALLS()->get_team_info(id, &full);
    if (status == B_OK)
    {
        memcpy(info, &full, size);
    }
    return status;
}

status_t _moni_get_next_team_info(int32 *cookie, haiku_team_info* info, size_t size)
{
    if (size > sizeof(haiku_team_info))
    {
        return B_BAD_VALUE;
    }
    if (cookie == NULL || info == NULL)
    {
        return B_BAD_ADDRESS;
    }
    haiku_team_info full;
    status_t status = GET_SERVERCALLS()->get_next_team_info(cookie, &full);
    if (status == B_OK)
    {
        memcpy(info, &full, size);
    }
    return status;
}

status_t _moni_get_extended_team_info(team_id teamID, uint32 flags,
    void* buffer, size_t size, size_t* _sizeNeeded)
{
    return GET_SERVERCALLS()->get_extended_team_info(teamID, flags, buffer, size, _sizeNeeded);
}

haiku_pid_t _moni_process_info(haiku_pid_t process, int32 which)
{
    long status;
    switch (which)
    {
        case SESSION_ID:
            status = LINUX_SYSCALL1(__NR_getsid, process);
            break;
        case GROUP_ID:
            status = LINUX_SYSCALL1(__NR_getpgid, process);
            break;
        case PARENT_ID:
            status = LINUX_SYSCALL1(__NR_getppid, process);
            break;
        default:
            return B_BAD_VALUE;
            break;
    }

    if (status < 0)
    {
        return LinuxToB(-status);
    }

    return status;
}

haiku_pid_t _moni_setpgid(haiku_pid_t process, haiku_pid_t group)
{
    long result = LINUX_SYSCALL2(__NR_setpgid, process, group);
    if (result < 0)
    {
        return LinuxToB(-result);
    }

    result = LINUX_SYSCALL1(__NR_getpgid, process);
    if (result < 0)
    {
        return LinuxToB(-result);
    }

    return result;
}

haiku_pid_t _moni_setsid()
{
    long result = LINUX_SYSCALL0(__NR_setsid);
    if (result < 0)
    {
        return LinuxToB(-result);
    }

    return result;
}

}
