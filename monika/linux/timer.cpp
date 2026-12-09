// Before the host's <signal.h>, whose sigevent macros clash with it.
#include "haiku_signal.h"

#include <signal.h>
#include <time.h>

#include "BeDefs.h"
#include "errno_conversion.h"
#include "extended_commpage.h"
#include "haiku_errors.h"
#include "haiku_time.h"
#include "linux_cpu_timers.h"
#include "linux_subsystemlock.h"
#include "linux_syscall.h"
#include "signal_conversion.h"
#include "user_time_defs.h"

// The team's timers, by guest timer ID: the three predefined ones
// (USER_TIMER_REAL_TIME_ID and so on, created on first use) followed by those
// timer_create() makes. Each entry is a Linux timer ID, or one of:
static const int kTimerFree = -2;
static const int kTimerUnsupported = -1;
    // a predefined CPU-time timer the host cannot provide (WSL1)

static const int kMaxTimers = USER_TIMER_FIRST_USER_DEFINED_ID + MAX_USER_TIMERS_PER_TEAM;

static int32_t sTimerSubsystemLock = HYCLONE_SUBSYSTEM_LOCK_UNINITIALIZED;
static bool sTimersInitialized = false;
static int sTimers[kMaxTimers];

static int CreatePredefinedTimer(clockid_t linuxClock, int id)
{
    struct sigevent linuxSigevent = {};
    linuxSigevent.sigev_notify = SIGEV_SIGNAL;
    linuxSigevent.sigev_signo = SIGALRM;
    linuxSigevent.sigev_value.sival_int = id;

    timer_t linuxTimer;
    long status = LINUX_SYSCALL3(__NR_timer_create, linuxClock, &linuxSigevent, &linuxTimer);
    return status < 0 ? kTimerUnsupported : (int)(intptr_t)linuxTimer;
}

// Called with the lock held.
static void InitializeTimers()
{
    if (sTimersInitialized)
    {
        return;
    }

    for (int i = 0; i < kMaxTimers; ++i)
    {
        sTimers[i] = kTimerFree;
    }

    sTimers[USER_TIMER_REAL_TIME_ID]
        = CreatePredefinedTimer(CLOCK_REALTIME, USER_TIMER_REAL_TIME_ID);
    // CPU clocks fail on WSL1, where CLOCK_PROCESS_CPUTIME_ID is not supported.
    sTimers[USER_TIMER_TEAM_TOTAL_TIME_ID] = CreatePredefinedTimer(
        MAKE_PROCESS_CPUCLOCK(0, CPUCLOCK_SCHED), USER_TIMER_TEAM_TOTAL_TIME_ID);
    sTimers[USER_TIMER_TEAM_USER_TIME_ID] = CreatePredefinedTimer(
        MAKE_PROCESS_CPUCLOCK(0, CPUCLOCK_VIRT), USER_TIMER_TEAM_USER_TIME_ID);

    sTimersInitialized = true;
}

// The Linux timer for a guest timer ID, or a negative Haiku error.
// Called with the lock held.
static long LinuxTimerFor(int32 timerID)
{
    InitializeTimers();

    if (timerID < 0 || timerID >= kMaxTimers || sTimers[timerID] == kTimerFree)
    {
        return B_BAD_VALUE;
    }

    if (sTimers[timerID] == kTimerUnsupported)
    {
        return HAIKU_POSIX_ENOSYS;
    }

    return sTimers[timerID];
}

static void TimespecToInfo(const struct itimerspec& linuxInfo, int overrun,
    struct user_timer_info* info)
{
    info->remaining_time = linuxInfo.it_value.tv_sec * 1000000LL + linuxInfo.it_value.tv_nsec / 1000;
    info->interval = linuxInfo.it_interval.tv_sec * 1000000LL + linuxInfo.it_interval.tv_nsec / 1000;
    info->overrun_count = overrun < 0 ? 0 : overrun;
}

extern "C"
{

// A forked child has none of its parent's Linux timers (called by
// _moni_fork in the child).
void MonikaResetTimersAfterFork()
{
    sTimerSubsystemLock = HYCLONE_SUBSYSTEM_LOCK_UNINITIALIZED;
    sTimersInitialized = false;
}

int32 _moni_create_timer(haiku_clockid_t clockID, thread_id threadID, uint32 flags,
    const struct haiku_sigevent* event,
    const struct thread_creation_attributes* threadAttributes)
{
    (void)flags;
    (void)threadAttributes;

    // Timers bound to one thread (threadID >= 0) and SIGEV_THREAD
    // notifications, where the kernel starts a thread, are not implemented.
    if (threadID >= 0)
    {
        return B_NOT_SUPPORTED;
    }

    clockid_t linuxClock;
    switch (clockID)
    {
        case HAIKU_CLOCK_MONOTONIC:
            linuxClock = CLOCK_MONOTONIC;
            break;
        case HAIKU_CLOCK_REALTIME:
            linuxClock = CLOCK_REALTIME;
            break;
        case HAIKU_CLOCK_PROCESS_CPUTIME_ID:
            linuxClock = CLOCK_PROCESS_CPUTIME_ID;
            break;
        case HAIKU_CLOCK_THREAD_CPUTIME_ID:
            linuxClock = CLOCK_THREAD_CPUTIME_ID;
            break;
        default:
            // A positive ID is another team's CPU clock.
            return clockID > 0 ? B_NOT_SUPPORTED : B_BAD_VALUE;
    }

    struct haiku_sigevent guestEvent = {};
    if (event != NULL)
    {
        guestEvent = *event;
    }
    else
    {
        // As the system's kernel: SIGALRM, with the timer ID as its value
        // (filled in below).
        guestEvent.sigev_notify = HAIKU_SIGEV_SIGNAL;
        guestEvent.sigev_signo = HAIKU_SIGALRM;
    }

    struct sigevent linuxSigevent = {};
    switch (guestEvent.sigev_notify)
    {
        case HAIKU_SIGEV_NONE:
            linuxSigevent.sigev_notify = SIGEV_NONE;
            break;
        case HAIKU_SIGEV_SIGNAL:
        {
            int linuxSignal = SignalBToLinux(guestEvent.sigev_signo);
            if (linuxSignal <= 0)
            {
                return B_BAD_VALUE;
            }
            linuxSigevent.sigev_notify = SIGEV_SIGNAL;
            linuxSigevent.sigev_signo = linuxSignal;
            break;
        }
        case HAIKU_SIGEV_THREAD:
            return B_NOT_SUPPORTED;
        default:
            return B_BAD_VALUE;
    }

    auto lock = SubsystemLock(sTimerSubsystemLock);
    InitializeTimers();

    int timerID = USER_TIMER_FIRST_USER_DEFINED_ID;
    while (timerID < kMaxTimers && sTimers[timerID] != kTimerFree)
    {
        ++timerID;
    }
    if (timerID == kMaxTimers)
    {
        return HAIKU_POSIX_EAGAIN;
    }

    if (event == NULL)
    {
        guestEvent.sigev_value.sival_int = timerID;
    }
    linuxSigevent.sigev_value.sival_ptr = guestEvent.sigev_value.sival_ptr;

    timer_t linuxTimer;
    long status = LINUX_SYSCALL3(__NR_timer_create, linuxClock, &linuxSigevent, &linuxTimer);
    if (status < 0)
    {
        return LinuxToB(-status);
    }

    sTimers[timerID] = (int)(intptr_t)linuxTimer;
    return timerID;
}

status_t _moni_delete_timer(int32 timerID, thread_id threadID)
{
    (void)threadID;

    if (timerID < USER_TIMER_FIRST_USER_DEFINED_ID)
    {
        // The predefined timers cannot be deleted.
        return B_BAD_VALUE;
    }

    auto lock = SubsystemLock(sTimerSubsystemLock);
    long linuxTimer = LinuxTimerFor(timerID);
    if (linuxTimer < 0)
    {
        return linuxTimer;
    }

    LINUX_SYSCALL1(__NR_timer_delete, (timer_t)linuxTimer);
    sTimers[timerID] = kTimerFree;
    return B_OK;
}

status_t _moni_get_timer(int32 timerID, thread_id threadID, struct user_timer_info* info)
{
    (void)threadID;

    if (info == NULL)
    {
        return B_BAD_ADDRESS;
    }

    auto lock = SubsystemLock(sTimerSubsystemLock);
    long linuxTimer = LinuxTimerFor(timerID);
    if (linuxTimer < 0)
    {
        return linuxTimer;
    }

    struct itimerspec linuxInfo;
    long status = LINUX_SYSCALL2(__NR_timer_gettime, (timer_t)linuxTimer, &linuxInfo);
    if (status < 0)
    {
        return LinuxToB(-status);
    }

    int overrun = LINUX_SYSCALL1(__NR_timer_getoverrun, (timer_t)linuxTimer);
    TimespecToInfo(linuxInfo, overrun, info);
    return B_OK;
}

status_t _moni_set_timer(int32 timerID, thread_id threadID,
    bigtime_t startTime, bigtime_t interval,
    uint32 flags, struct user_timer_info* oldInfo)
{
    // Setting for a specific thread id is not supported.
    (void)threadID;

    if (startTime < 0 || interval < 0)
    {
        return B_BAD_VALUE;
    }

    auto lock = SubsystemLock(sTimerSubsystemLock);
    long linuxTimer = LinuxTimerFor(timerID);
    if (linuxTimer < 0)
    {
        return linuxTimer;
    }

    struct itimerspec linuxNewInfo;
    linuxNewInfo.it_value.tv_sec = startTime / 1000000;
    linuxNewInfo.it_value.tv_nsec = (startTime % 1000000) * 1000;
    linuxNewInfo.it_interval.tv_sec = interval / 1000000;
    linuxNewInfo.it_interval.tv_nsec = (interval % 1000000) * 1000;

    int linuxFlags = 0;
    if (flags & B_ABSOLUTE_TIMEOUT)
        linuxFlags |= TIMER_ABSTIME;

    int overrun = oldInfo != NULL
        ? LINUX_SYSCALL1(__NR_timer_getoverrun, (timer_t)linuxTimer) : 0;
    struct itimerspec linuxOldInfo;
    long status = LINUX_SYSCALL4(__NR_timer_settime, (timer_t)linuxTimer, linuxFlags,
        &linuxNewInfo, &linuxOldInfo);
    if (status < 0)
    {
        return LinuxToB(-status);
    }

    if (oldInfo != NULL)
    {
        TimespecToInfo(linuxOldInfo, overrun, oldInfo);
    }

    return B_OK;
}

}
