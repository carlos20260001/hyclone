#ifndef __LINUX_SYSCALLS_DEBUG__
#define __LINUX_SYSCALLS_DEBUG__

__attribute__ ((noreturn))
void panic(const char* message);

void trace(const char* message);

// Runs `statement` the first time this call site is reached in the
// process, never again. For diagnostics on paths a guest can take on
// every call (an unsupported flag, ioctl, option, signal code, or a stub):
// printed each time, a program that loops over one writes without bound
// (pthread_kill's SI_TKILL once wrote 23 MB in 40 s). The flag is an
// atomic exchange: safe in signal handlers, no lock, no allocation.
#define ONCE(statement) \
    do \
    { \
        static int onceReported = 0; \
        if (__atomic_exchange_n(&onceReported, 1, __ATOMIC_RELAXED) == 0) \
        { \
            statement; \
        } \
    } while (0)

// trace() for such paths: the message, once per call site and process.
// `message` must be a string literal.
#define trace_once(message) ONCE(trace(message " (reported once)"))

#endif