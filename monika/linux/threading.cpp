#include <cerrno>
#include <cstring>
#include <linux/futex.h>
#include <sys/types.h>
#include <time.h>

#include "BeDefs.h"
#include "errno_conversion.h"
#include "extended_commpage.h"
#include "haiku_errors.h"
#include "haiku_semaphore.h"
#include "haiku_thread.h"
#include "haiku_time.h"
#include "haiku_tls.h"
#include "linux_debug.h"
#include "linux_syscall.h"
#include "user_mutex_defs.h"
#include "user_thread_defs.h"

extern "C"
{

thread_id _moni_spawn_thread(void* attributes)
{
    long status = GET_HOSTCALLS()->spawn_thread(attributes);

    if (status < 0)
    {
        return LinuxToB(-status);
    }

    return status;
}

// thread.cpp:thread_suspend_thread: a thread that suspends itself stops at
// once, until resume_thread. The server only marks the caller; its own
// wait_for_resume stops it (another thread is stopped by the server).
status_t _moni_suspend_thread(thread_id thread)
{
    status_t status = GET_SERVERCALLS()->suspend_thread(thread);
    if (status == B_OK && thread == (thread_id)LINUX_SYSCALL0(__NR_gettid))
        GET_SERVERCALLS()->wait_for_resume();
    return status;
}
status_t _moni_resume_thread(thread_id thread)
{
    return GET_SERVERCALLS()->resume_thread(thread);
}

status_t _moni_block_thread(uint32 flags, bigtime_t timeout)
{
    return GET_SERVERCALLS()->block_thread(flags, timeout);
}

status_t _moni_unblock_thread(thread_id thread, status_t status)
{
    return GET_SERVERCALLS()->unblock_thread(thread, status);
}

// As the system's _user_unblock_threads (kernel/thread.cpp): at most 128
// threads, each unblocked as unblock_thread does; a thread that cannot be
// unblocked does not stop the others, and the call itself succeeds.
status_t _moni_unblock_threads(thread_id* threads, uint32 count, status_t status)
{
    if (threads == NULL)
    {
        return B_BAD_ADDRESS;
    }
    if (count > 128)
    {
        return B_BAD_VALUE;
    }

    for (uint32 i = 0; i < count; i++)
    {
        GET_SERVERCALLS()->unblock_thread(threads[i], status);
    }

    return B_OK;
}

// kill_thread (thread.cpp:thread_kill_thread sends SIGKILLTHR): the server
// checks the thread and the caller's permission and signals the thread,
// whose handler in the loader ends its servercall and the thread.
status_t _moni_kill_thread(thread_id thread)
{
    return GET_SERVERCALLS()->kill_thread(thread);
}

// wait_for_objects (events/wait_for_objects.cpp:_user_wait_for_objects): the
// server waits on its semaphores, ports and threads and on copies of the
// descriptors at once; the wait is interruptible as the kernel's.
ssize_t _moni_wait_for_objects(void* infos, int numInfos, uint32 flags, bigtime_t timeout)
{
    return GET_SERVERCALLS()->wait_for_objects(infos, numInfos, flags, timeout);
}

status_t _moni_send_data(thread_id thread, int32 code, const void* buffer, size_t size)
{
    return GET_SERVERCALLS()->send_data(thread, code, buffer, size);
}

int32 _moni_receive_data(thread_id* _sender, void* buffer, size_t size)
{
    return GET_SERVERCALLS()->receive_data(_sender, buffer, size);
}

status_t _moni_exit_thread(status_t returnValue)
{
    GET_HOSTCALLS()->exit_thread(returnValue);
    return 0;
}

void _moni_thread_yield(void)
{
    LINUX_SYSCALL0(__NR_sched_yield);
}

status_t _moni_wait_for_thread_etc(thread_id thread, uint32 flags, bigtime_t timeout,
    status_t* _returnCode)
{
    long status = GET_HOSTCALLS()->wait_for_thread(thread, flags, timeout, _returnCode);
    if (status < 0)
    {
        return LinuxToB(-status);
    }
    return 0;
}

// find_thread(NULL) is the calling thread (thread ids are Linux thread ids).
// Looking a thread up by name needs the server, which has no such call yet
// (docs/goals/specs/S3-new-syscalls.md).
thread_id _moni_find_thread(const char* name)
{
    if (name == NULL)
    {
        return LINUX_SYSCALL0(__NR_gettid);
    }
    return B_NAME_NOT_FOUND;
}

status_t _moni_get_thread_info(thread_id id, haiku_thread_info* info)
{
    return GET_SERVERCALLS()->get_thread_info(id, info);
}

status_t _moni_get_next_thread_info(team_id team, int32* cookie,
    haiku_thread_info* info)
{
    return GET_SERVERCALLS()->get_next_thread_info(team, cookie, info);
}

status_t _moni_rename_thread(thread_id thread, const char* newName)
{
    return GET_SERVERCALLS()->rename_thread(thread, newName, strlen(newName));
}

status_t _moni_set_thread_priority(thread_id id, int32 newPriority)
{
    // This is a privileged syscall so we'll have to rely on the server.
    return GET_SERVERCALLS()->set_thread_priority(id, newPriority);
}

status_t _moni_mutex_lock(int32* mutex, const char* name,
    uint32 flags, bigtime_t timeout)
{
    return GET_HOSTCALLS()->mutex_lock(mutex, name, flags, timeout);
}

status_t _moni_mutex_unblock(int32* mutex, uint32 flags)
{
    return GET_HOSTCALLS()->mutex_unblock(mutex, flags);
}

// The system passes (fromMutex, fromFlags, toMutex, name, toFlags, timeout).
// This used to take five arguments and so read fromFlags as the toMutex
// pointer (docs/goals/specs/S2-abi-mismatches.md).
status_t _moni_mutex_switch_lock(int32* fromMutex, uint32 fromFlags,
    int32* toMutex, const char* name, uint32 toFlags, bigtime_t timeout)
{
    return GET_HOSTCALLS()->mutex_switch_lock(fromMutex, fromFlags, toMutex, name, toFlags, timeout);
}

// Unnamed POSIX semaphores (sem_init): libroot keeps the value in the
// sem_t and calls these only when it must wait or wake. As the system's
// kernel/locks/user_mutex.cpp (_user_mutex_sem_acquire,
// user_mutex_sem_acquire_locked, user_mutex_sem_release), the value is the
// number of free units, or -1 when threads may be waiting; here the
// waiting is a host futex on the value itself. A woken waiter that takes
// the last unit leaves -1 behind (other waiters may still sleep), so the
// next sem_post always comes here to wake them.
static long mutex_sem_futex(int32* sem, int op, int32 value, const struct timespec* at,
    uint32 flags, bool realTime)
{
    if ((flags & B_USER_MUTEX_SHARED) == 0)
    {
        op |= FUTEX_PRIVATE_FLAG;
    }
    if (realTime)
    {
        op |= FUTEX_CLOCK_REALTIME;
    }
    return LINUX_SYSCALL6(__NR_futex, sem, op, value, at, NULL, FUTEX_BITSET_MATCH_ANY);
}

status_t _moni_mutex_sem_acquire(int32* sem, const char* name, uint32 flags,
    bigtime_t timeout)
{
    (void)name;
    if (sem == NULL || ((uintptr_t)sem) % 4 != 0)
    {
        return B_BAD_ADDRESS;
    }

    // The deadline: absolute on the clock the flags name, relative from
    // now on the monotonic clock (system_time()'s), or none.
    bool realTime = (flags & B_TIMEOUT_REAL_TIME_BASE) != 0;
    bool immediate = false;
    struct timespec deadline;
    struct timespec* at = NULL;
    if ((flags & B_RELATIVE_TIMEOUT) != 0 && timeout != B_INFINITE_TIMEOUT)
    {
        if (timeout <= 0)
        {
            // ConditionVariableEntry::Wait: B_WOULD_BLOCK.
            immediate = true;
        }
        else
        {
            struct timespec now;
            LINUX_SYSCALL2(__NR_clock_gettime, CLOCK_MONOTONIC, &now);
            int64_t micros = (int64_t)now.tv_sec * 1000000 + now.tv_nsec / 1000;
            if (__builtin_add_overflow(micros, timeout, &micros))
            {
                micros = INT64_MAX;
            }
            deadline.tv_sec = micros / 1000000;
            deadline.tv_nsec = (micros % 1000000) * 1000;
            at = &deadline;
        }
        realTime = false;
    }
    else if ((flags & B_ABSOLUTE_TIMEOUT) != 0 && timeout != B_INFINITE_TIMEOUT)
    {
        if (timeout < 0)
        {
            return B_TIMED_OUT;
        }
        deadline.tv_sec = timeout / 1000000;
        deadline.tv_nsec = (timeout % 1000000) * 1000;
        at = &deadline;
    }
    else
    {
        realTime = false;
    }

    bool woken = false;
    while (true)
    {
        // Take a unit, or mark the semaphore contended (-1).
        int32 oldValue = __atomic_load_n(sem, __ATOMIC_ACQUIRE);
        while (oldValue > -1)
        {
            int32 newValue = (woken && oldValue == 1) ? -1 : oldValue - 1;
            if (__atomic_compare_exchange_n(sem, &oldValue, newValue, false,
                    __ATOMIC_ACQ_REL, __ATOMIC_ACQUIRE))
            {
                if (oldValue > 0)
                {
                    return B_OK;
                }
                break;
            }
        }

        if (immediate)
        {
            return B_WOULD_BLOCK;
        }

        long result = mutex_sem_futex(sem, FUTEX_WAIT_BITSET, -1, at, flags, realTime);
        if (result == -ETIMEDOUT)
        {
            return B_TIMED_OUT;
        }
        if (result == -EINTR)
        {
            return B_INTERRUPTED;
        }
        // Woken, or the value was no longer -1: look again.
        woken = true;
    }
}

status_t _moni_mutex_sem_release(int32* sem, uint32 flags)
{
    if (sem == NULL || ((uintptr_t)sem) % 4 != 0)
    {
        return B_BAD_ADDRESS;
    }

    // As user_mutex_sem_release with nobody waiting: -1 becomes 1, a
    // positive value one more. Then a waiter, if any, is woken to take it.
    int32 oldValue = __atomic_load_n(sem, __ATOMIC_ACQUIRE);
    while (!__atomic_compare_exchange_n(sem, &oldValue, oldValue + (oldValue < 0 ? 2 : 1),
            false, __ATOMIC_ACQ_REL, __ATOMIC_ACQUIRE))
    {
    }
    mutex_sem_futex(sem, FUTEX_WAKE_BITSET, 1, NULL, flags, false);

    return B_OK;
}

sem_id _moni_create_sem(int count, const char *name)
{
    return GET_SERVERCALLS()->create_sem(count, name, (name == NULL) ? 0 : strlen(name));
}

status_t _moni_acquire_sem(sem_id id)
{
    return GET_SERVERCALLS()->acquire_sem(id);
}

status_t _moni_acquire_sem_etc(sem_id id, uint32 count, uint32 flags,
    bigtime_t timeout)
{
    return GET_SERVERCALLS()->acquire_sem_etc(id, count, flags, timeout);
}

status_t _moni_release_sem(sem_id id)
{
    return GET_SERVERCALLS()->release_sem(id);
}

status_t _moni_release_sem_etc(sem_id id, uint32 count, uint32 flags)
{
    return GET_SERVERCALLS()->release_sem_etc(id, count, flags);
}

status_t _moni_delete_sem(sem_id id)
{
    return GET_SERVERCALLS()->delete_sem(id);
}

status_t _moni_get_sem_count(sem_id id, int32* thread_count)
{
    return GET_SERVERCALLS()->get_sem_count(id, thread_count);
}

status_t _moni_realtime_sem_open(const char* name, int openFlagsOrShared,
    haiku_mode_t mode, uint32 semCount, haiku_sem_t* userSem, haiku_sem_t** _usedUserSem)
{
    long status = GET_HOSTCALLS()->realtime_sem_open(name, openFlagsOrShared, mode, semCount, userSem, _usedUserSem);
    if (status < 0)
    {
        return LinuxToB(-status);
    }
    return 0;
}

status_t _moni_snooze_etc(bigtime_t time, int timebase, int32 flags, bigtime_t* _remainingTime)
{
    int linuxClockid;
    switch (timebase)
    {
        static_assert(B_SYSTEM_TIMEBASE == HAIKU_CLOCK_MONOTONIC, "Something in Haiku's ABI has changed.");
        // case HAIKU_CLOCK_MONOTONIC
        case B_SYSTEM_TIMEBASE:
            linuxClockid = CLOCK_MONOTONIC;
        break;
        case HAIKU_CLOCK_REALTIME:
            linuxClockid = CLOCK_REALTIME;
        break;
        case HAIKU_CLOCK_PROCESS_CPUTIME_ID:
            linuxClockid = CLOCK_PROCESS_CPUTIME_ID;
        break;
        case HAIKU_CLOCK_THREAD_CPUTIME_ID:
            linuxClockid = CLOCK_THREAD_CPUTIME_ID;
        default:
            trace_once("_kern_snooze_etc: unknown timebase.");
            return B_BAD_VALUE;
        break;
    }

    int linuxFlags = 0;

    if (flags == B_ABSOLUTE_TIMEOUT)
    {
        linuxFlags = TIMER_ABSTIME;
    }

    struct timespec linuxRequest;
    struct timespec linuxRemaining;

    linuxRequest.tv_sec = time / 1000000;
    linuxRequest.tv_nsec = (time % 1000000) * 1000;

    long status = LINUX_SYSCALL4(__NR_clock_nanosleep, linuxClockid, linuxFlags, &linuxRequest, &linuxRemaining);

    if (_remainingTime != NULL)
    {
        *_remainingTime = linuxRemaining.tv_sec * 1000000 + linuxRemaining.tv_nsec / 1000;
    }

    if (status < 0)
    {
        return LinuxToB(-status);
    }

    return B_OK;
}

}
