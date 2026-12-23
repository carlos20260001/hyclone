#include <atomic>
#include <cerrno>
#include <csignal>
#include <cstdint>
#include <cstdlib>
#include <cstring>
#include <fcntl.h>
#include <filesystem>
#include <iostream>
#include <pthread.h>
#include <stdexcept>
#include <string>
#include <sys/prctl.h>
#include <sys/socket.h>
#include <sys/syscall.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <unistd.h>

#include "extended_signal.h"
#include "haiku_errors.h"
#include "hyclone_paths.h"
#include "loader_protectedfd.h"
#include "loader_servercalls.h"
#include "loader_vchroot.h"
#include "servercalls.h"

static std::atomic<int> sMinProtectedFd = sysconf(_SC_OPEN_MAX);

class ServerConnection
{
private:
    int _socket;
    // The requests sent on _socket: the server numbers a connection's calls
    // as they come, so this is the number of the call in progress, which an
    // interruption names (interrupt_call).
    uint64_t _calls;
    struct sockaddr_un _addr;

public:
    ServerConnection();
    ~ServerConnection();

    bool Connect(bool forceReconnect = false);
    void Disconnect();

    bool IsConnected() const { return _socket != -1; }
    bool SendRequest(const intptr_t* args, size_t size);
    bool Receive(void* data, size_t size);
    int ReceivePart(void* data, size_t size, size_t& received);
    void Interrupt(bool kill) const;
    void Abandon();

    int Socket() const { return _socket; }
    uint64_t Calls() const { return _calls; }
    void Use(int socket, uint64_t calls) { _socket = socket; _calls = calls; }

private:
    bool Send(const void* data, size_t size);
};

ServerConnection::ServerConnection()
{
    _socket = -1;
    _calls = 0;
    memset(&_addr, 0, sizeof(struct sockaddr_un));
    _addr.sun_family = AF_UNIX;
    auto hycloneSocketPath = hyclone_socket_path();
    strncpy(_addr.sun_path, hycloneSocketPath.c_str(), sizeof(_addr.sun_path) - 1);
}

ServerConnection::~ServerConnection()
{
    Disconnect();
}

bool ServerConnection::Connect(bool forceReconnect)
{
    if (IsConnected())
    {
        if (!forceReconnect)
            return true;
        int expected = _socket;
        sMinProtectedFd.compare_exchange_strong(expected, _socket + 1);
        close(_socket);
        _socket = -1;
    }

    _socket = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
    if (_socket < 0)
    {
        _socket = -1;
        return false;
    }
    _calls = 0;

    int ret = connect(_socket, (const struct sockaddr *)&_addr,
                   sizeof(struct sockaddr_un));
    if (ret == -1)
    {
        close(_socket);
        _socket = -1;
        return false;
    }

    int maxFd = sysconf(_SC_OPEN_MAX) - 1;
    while (maxFd >= 0 && fcntl(maxFd, F_GETFD) != -1)
    {
        --maxFd;
    }

    if (maxFd >= 0)
    {
        int expected = maxFd + 1;
        sMinProtectedFd.compare_exchange_strong(expected, maxFd);
        dup2(_socket, maxFd);
        close(_socket);
        _socket = maxFd;
    }

    // Somehow SOCK_CLOEXEC doesn't work on WSL1.
    fcntl(_socket, F_SETFD, FD_CLOEXEC);

    intptr_t args[HYCLONE_SERVERCALL_MAX_ARGS + 1] =
        { SERVERCALL_ID_connect, getpid(), syscall(SYS_gettid), getuid(), getgid(), geteuid(), getegid() };
    intptr_t returnCode = -1;

    if (!SendRequest(args, sizeof(args))) goto fail;
    if (!Receive(&returnCode, sizeof(returnCode))) goto fail;
    if (returnCode != 0) goto fail;

    {
        // The server has no CAP_SYS_PTRACE. When Yama's ptrace_scope is 1 it
        // can only reach this process's memory if this process names it as
        // its ptracer. Only the server's own PID is allowed, never "any".
        // The socket lives in the user's mode 0700 runtime directory, so the
        // process answering on it is this user's server.
        intptr_t pidArgs[HYCLONE_SERVERCALL_MAX_ARGS + 1] = { SERVERCALL_ID_get_server_pid };
        intptr_t serverPid = -1;
        if (!SendRequest(pidArgs, sizeof(pidArgs))) goto fail;
        if (!Receive(&serverPid, sizeof(serverPid))) goto fail;
        if (serverPid > 0)
        {
            // Fails with EINVAL when Yama is not built in; nothing to do then.
            prctl(PR_SET_PTRACER, (unsigned long)serverPid, 0, 0, 0);
        }
    }

    return true;
fail:
    int expected = _socket;
    sMinProtectedFd.compare_exchange_strong(expected, _socket + 1);
    close(_socket);
    _socket = -1;
    return false;
}

void ServerConnection::Disconnect()
{
    if (IsConnected())
    {
        intptr_t args[HYCLONE_SERVERCALL_MAX_ARGS + 1] = { SERVERCALL_ID_disconnect, 0, 0, 0, 0, 0, 0 };
        intptr_t returnCode = -1;
        SendRequest(args, sizeof(args));
        Receive(&returnCode, sizeof(returnCode));
        int expected = _socket;
        sMinProtectedFd.compare_exchange_strong(expected, _socket + 1);
        close(_socket);
        _socket = -1;
    }
}

bool ServerConnection::Send(const void* data, size_t size)
{
    size_t sent = 0;
    while (sent < size)
    {
        ssize_t ret = write(_socket, (const char*)data + sent, size - sent);
        if (ret == -1 && errno == EINTR)
        {
            continue;
        }
        if (ret == -1)
        {
            return false;
        }
        sent += ret;
    }
    return true;
}

// Sends one request: the server counts it as the connection's next call.
bool ServerConnection::SendRequest(const intptr_t* args, size_t size)
{
    _calls++;
    return Send(args, size);
}

// Reads the rest of a reply: 0 once all of it is in, EINTR when a signal
// handler without SA_RESTART interrupted the read (what was read is kept in
// received), -1 when the connection failed.
int ServerConnection::ReceivePart(void* data, size_t size, size_t& received)
{
    while (received < size)
    {
        ssize_t ret = read(_socket, (char*)data + received, size - received);
        if (ret == -1 && errno == EINTR)
        {
            return EINTR;
        }
        if (ret <= 0)
        {
            return -1;
        }
        received += ret;
    }
    return 0;
}

bool ServerConnection::Receive(void* data, size_t size)
{
    size_t received = 0;
    int status;
    while ((status = ReceivePart(data, size, received)) == EINTR)
    {
    }
    return status == 0;
}

// Tells the server that the call in progress on this connection (the last
// request sent) was interrupted on the host: by a caught signal whose
// handler has no SA_RESTART, or by a kill. The server ends the call's
// interruptible waits with B_INTERRUPTED (as the kernel's thread_block for
// B_CAN_INTERRUPT and B_KILL_CAN_INTERRUPT); a call that has ended is left
// alone. On a connection of its own, as a request's acknowledgement, since
// the server reads this one only after the call. Async-signal-safe: system
// calls and the address built at construction only, nothing allocated.
void ServerConnection::Interrupt(bool kill) const
{
    int fd = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
    if (fd < 0)
    {
        return;
    }
    int saved = errno;
    int ret;
    do
    {
        ret = connect(fd, (const struct sockaddr *)&_addr, sizeof(struct sockaddr_un));
    } while (ret == -1 && errno == EINTR);
    if (ret == 0)
    {
        intptr_t args[HYCLONE_SERVERCALL_MAX_ARGS + 1] =
            { SERVERCALL_ID_interrupt_call, getpid(), syscall(SYS_gettid),
              (intptr_t)_calls, kill ? 1 : 0 };
        size_t sent = 0;
        while (sent < sizeof(args))
        {
            ssize_t n = write(fd, (const char*)args + sent, sizeof(args) - sent);
            if (n == -1 && errno == EINTR)
            {
                continue;
            }
            if (n <= 0)
            {
                break;
            }
            sent += n;
        }
        intptr_t reply;
        size_t received = 0;
        while (sent == sizeof(args) && received < sizeof(reply))
        {
            ssize_t n = read(fd, (char*)&reply + received, sizeof(reply) - received);
            if (n == -1 && errno == EINTR)
            {
                continue;
            }
            if (n <= 0)
            {
                break;
            }
            received += n;
        }
    }
    close(fd);
    errno = saved;
}

// The thread is being killed: its call in progress ends (interrupt_call
// for a kill) and the connection is closed without a reply being read, so
// the server sees the thread gone. Async-signal-safe.
void ServerConnection::Abandon()
{
    if (!IsConnected())
    {
        return;
    }
    Interrupt(/* kill: */true);
    int expected = _socket;
    sMinProtectedFd.compare_exchange_strong(expected, _socket + 1);
    close(_socket);
    _socket = -1;
}

static intptr_t loader_hserver_call(servercall_id id, intptr_t a1, intptr_t a2, intptr_t a3, intptr_t a4, intptr_t a5, intptr_t a6);

#define HYCLONE_SERVERCALL0(name) \
    intptr_t loader_hserver_call_##name() \
    { \
        return loader_hserver_call(SERVERCALL_ID_##name, 0, 0, 0, 0, 0, 0); \
    }

#define HYCLONE_SERVERCALL1(name, arg1) \
    intptr_t loader_hserver_call_##name(arg1 a1) \
    { \
        return loader_hserver_call(SERVERCALL_ID_##name, (intptr_t)a1, 0, 0, 0, 0, 0); \
    }
#define HYCLONE_SERVERCALL2(name, arg1, arg2) \
    intptr_t loader_hserver_call_##name(arg1 a1, arg2 a2) \
    { \
        return loader_hserver_call(SERVERCALL_ID_##name, (intptr_t)a1, (intptr_t)a2, 0, 0, 0, 0); \
    }
#define HYCLONE_SERVERCALL3(name, arg1, arg2, arg3) \
    intptr_t loader_hserver_call_##name(arg1 a1, arg2 a2, arg3 a3) \
    { \
        return loader_hserver_call(SERVERCALL_ID_##name, (intptr_t)a1, (intptr_t)a2, (intptr_t)a3, 0, 0, 0); \
    }
#define HYCLONE_SERVERCALL4(name, arg1, arg2, arg3, arg4) \
    intptr_t loader_hserver_call_##name(arg1 a1, arg2 a2, arg3 a3, arg4 a4) \
    { \
        return loader_hserver_call(SERVERCALL_ID_##name, (intptr_t)a1, (intptr_t)a2, (intptr_t)a3, (intptr_t)a4, 0, 0); \
    }
#define HYCLONE_SERVERCALL5(name, arg1, arg2, arg3, arg4, arg5) \
    intptr_t loader_hserver_call_##name(arg1 a1, arg2 a2, arg3 a3, arg4 a4, arg5 a5) \
    { \
        return loader_hserver_call(SERVERCALL_ID_##name, (intptr_t)a1, (intptr_t)a2, (intptr_t)a3, (intptr_t)a4, (intptr_t)a5, 0); \
    }
#define HYCLONE_SERVERCALL6(name, arg1, arg2, arg3, arg4, arg5, arg6) \
    intptr_t loader_hserver_call_##name(arg1 a1, arg2 a2, arg3 a3, arg4 a4, arg5 a5, arg6 a6) \
    { \
        return loader_hserver_call(SERVERCALL_ID_##name, (intptr_t)a1, (intptr_t)a2, (intptr_t)a3, (intptr_t)a4, (intptr_t)a5, (intptr_t)a6); \
    }

#include "servercall_defs.h"

#undef HYCLONE_SERVERCALL0
#undef HYCLONE_SERVERCALL1
#undef HYCLONE_SERVERCALL2
#undef HYCLONE_SERVERCALL3
#undef HYCLONE_SERVERCALL4
#undef HYCLONE_SERVERCALL5
#undef HYCLONE_SERVERCALL6

// One connection per THREAD.
thread_local ServerConnection gServerConnection;
thread_local bool gServerThreadInit = false;

static bool loader_hserver_thread_init();

intptr_t loader_hserver_call(servercall_id id, intptr_t a1, intptr_t a2, intptr_t a3, intptr_t a4, intptr_t a5, intptr_t a6)
{
    if (!gServerThreadInit)
    {
        gServerThreadInit = loader_hserver_thread_init();
    }

    intptr_t args[HYCLONE_SERVERCALL_MAX_ARGS + 1] = { id, a1, a2, a3, a4, a5, a6 };
    if (!gServerConnection.Connect())
    {
        return HAIKU_POSIX_ENOSYS;
    }

    if (!gServerConnection.SendRequest(args, sizeof(args)))
    {
        gServerConnection.Disconnect();
        return HAIKU_POSIX_ENOSYS;
    }

    // A signal handler without SA_RESTART interrupts the read of the reply
    // after it ran: as the kernel's interruptible waits, the call then ends
    // with B_INTERRUPTED if it is in, or comes to, such a wait. The server is
    // told, and the reply read on (with SA_RESTART the read goes on by
    // itself and the call keeps waiting, as a restarted syscall does).
    intptr_t result;
    size_t received = 0;
    int status;
    while ((status = gServerConnection.ReceivePart(&result, sizeof(result), received)) == EINTR)
    {
        gServerConnection.Interrupt(/* kill: */false);
    }
    if (status != 0)
    {
        gServerConnection.Disconnect();
        return HAIKU_POSIX_ENOSYS;
    }

    return result;
}

loader_hserver_saved_connection loader_hserver_use_socket(int socket)
{
    loader_hserver_saved_connection saved = { gServerConnection.Socket(), gServerConnection.Calls() };
    // request_ack and request_read, the first calls on a request's
    // connection, were sent outside this class.
    gServerConnection.Use(socket, 2);
    return saved;
}

void loader_hserver_restore_socket(const loader_hserver_saved_connection& saved)
{
    gServerConnection.Use(saved.socket, saved.calls);
}

// SIGKILLTHR (kill_thread, thread.cpp:thread_kill_thread): the thread's call
// in progress ends and the thread exits; a killed main thread takes the team
// with it, killed by SIGKILLTHR (signal.cpp:handle_signals). Async-signal-safe
// up to pthread_exit, which unwinds the thread as loader_exit_thread does.
static void loader_handle_kill_thread(int sig, siginfo_t* info, void* context)
{
    if (syscall(SYS_gettid) == getpid())
    {
        struct sigaction action;
        memset(&action, 0, sizeof(action));
        action.sa_handler = SIG_DFL;
        sigaction(sig, &action, NULL);
        sigset_t set;
        sigemptyset(&set);
        sigaddset(&set, sig);
        sigprocmask(SIG_UNBLOCK, &set, NULL);
        syscall(SYS_tgkill, getpid(), getpid(), sig);
        _exit(1);
    }
    gServerConnection.Abandon();
    pthread_exit(NULL);
}

bool loader_init_kill_thread()
{
    struct sigaction action;
    memset(&action, 0, sizeof(action));
    action.sa_sigaction = loader_handle_kill_thread;
    action.sa_flags = SA_SIGINFO;
    sigfillset(&action.sa_mask);
    return sigaction(SIGKILLTHR, &action, NULL) == 0;
}

bool loader_hserver_child_atfork()
{
    if (!gServerConnection.Connect(/* forceReconnect: */true))
    {
        return false;
    }
    return loader_hserver_call(SERVERCALL_ID_wait_for_fork_unlock, 0, 0, 0, 0, 0, 0) == 0;
}

static bool loader_hserver_thread_init()
{
    return gServerConnection.Connect();
}

bool loader_init_servercalls()
{
    bool success = gServerConnection.Connect();
    if (success)
    {
        return true;
    }

    std::cerr << "Attempting to launch HyClone server..." << std::endl;

    pid_t pid = fork();
    if (pid == 0)
    {
        std::filesystem::path server_path = std::filesystem::canonical("/proc/self/exe").parent_path() / "hyclone_server";

        const char* argv[] = { server_path.c_str(), NULL };
        execv(argv[0], (char* const*)argv);
        _exit(1);
    }

    if (pid == -1)
    {
        return false;
    }

    if (waitpid(pid, NULL, 0) == -1)
    {
        return false;
    }

    // Here, the server should have daemonized and is listening to the socket.

    if (!gServerConnection.Connect())
    {
        return false;
    }

    return true;
}

bool loader_is_protected_fd(int fd)
{
    return fd >= sMinProtectedFd;
}