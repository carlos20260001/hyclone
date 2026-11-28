// Regression tests for peer authentication (fork security fix F2).
//
// Upstream hyclone_server registered whatever PID and TID a client claimed in
// its connect call, and then read and wrote that PID's memory. Installed with
// file capabilities (CAP_SYS_PTRACE), that let any local user write into a
// root process. This program talks the raw wire protocol, like an attacker
// would, and checks that the server refuses every identity the kernel does
// not confirm.
//
// Usage: peer_auth_test <path to the server socket> [--expect-vulnerable]
//
// --expect-vulnerable inverts the fake-PID check, so the same program shows
// the bug against an upstream server (same user only: the victim opens itself
// to any ptracer, standing in for the capabilities upstream installs).
//
// Exit status: 0 when every check matched, 1 otherwise.

#include <cerrno>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <signal.h>
#include <sys/prctl.h>
#include <sys/socket.h>
#include <sys/syscall.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <unistd.h>

#include "haiku_errors.h"
#include "servercalls.h"

namespace
{

const char* sSocketPath;
int sFailures = 0;

void Check(bool condition, const char* what)
{
    printf("%s: %s\n", condition ? "PASS" : "FAIL", what);
    if (!condition)
        ++sFailures;
}

int Connect()
{
    int fd = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
    if (fd < 0)
        return -1;
    sockaddr_un addr;
    memset(&addr, 0, sizeof(addr));
    addr.sun_family = AF_UNIX;
    strncpy(addr.sun_path, sSocketPath, sizeof(addr.sun_path) - 1);
    if (connect(fd, (sockaddr*)&addr, sizeof(addr)) != 0)
    {
        close(fd);
        return -1;
    }
    return fd;
}

// Sends one servercall and returns the server's reply, or INTPTR_MIN when the
// connection failed or was closed.
intptr_t Call(int fd, intptr_t id, intptr_t a1 = 0, intptr_t a2 = 0, intptr_t a3 = 0,
    intptr_t a4 = 0, intptr_t a5 = 0, intptr_t a6 = 0)
{
    intptr_t args[HYCLONE_SERVERCALL_MAX_ARGS + 1] = { id, a1, a2, a3, a4, a5, a6 };
    if (send(fd, args, sizeof(args), MSG_NOSIGNAL) != (ssize_t)sizeof(args))
        return INTPTR_MIN;
    intptr_t result;
    ssize_t got = recv(fd, &result, sizeof(result), MSG_WAITALL);
    if (got != (ssize_t)sizeof(result))
        return INTPTR_MIN;
    return result;
}

intptr_t ConnectAs(int fd, intptr_t pid, intptr_t tid)
{
    // Upstream's layout: pid, tid, uid, gid, euid, egid. The IDs are claims
    // too; the fixed server ignores them.
    return Call(fd, SERVERCALL_ID_connect, pid, tid, 0, 0, 0, 0);
}

const unsigned char kCanary = 0x41;
const size_t kCanarySize = 512;

// A process that is not a HyClone client. It reports the address of a buffer
// full of canary bytes, waits, then reports whether the buffer is intact.
struct Victim
{
    pid_t pid;
    uintptr_t address;
    int toVictim;
    int fromVictim;
};

alignas(64) unsigned char sVictimBuffer[kCanarySize];

bool StartVictim(Victim& victim)
{
    int down[2], up[2];
    if (pipe(down) != 0 || pipe(up) != 0)
        return false;

    pid_t pid = fork();
    if (pid < 0)
        return false;
    if (pid == 0)
    {
        close(down[1]);
        close(up[0]);
        // Stand-in for CAP_SYS_PTRACE: any process of this user may now
        // reach this one, even under Yama ptrace_scope=1.
        prctl(PR_SET_PTRACER, PR_SET_PTRACER_ANY, 0, 0, 0);
        memset(sVictimBuffer, kCanary, sizeof(sVictimBuffer));
        uintptr_t address = (uintptr_t)sVictimBuffer;
        if (write(up[1], &address, sizeof(address)) != sizeof(address))
            _exit(2);
        char go;
        if (read(down[0], &go, 1) != 1)
            _exit(2);
        bool intact = true;
        for (size_t i = 0; i < sizeof(sVictimBuffer); ++i)
            intact = intact && sVictimBuffer[i] == kCanary;
        char answer = intact ? 'I' : 'C';
        if (write(up[1], &answer, 1) != 1)
            _exit(2);
        _exit(0);
    }

    close(down[0]);
    close(up[1]);
    victim.pid = pid;
    victim.toVictim = down[1];
    victim.fromVictim = up[0];
    return read(up[0], &victim.address, sizeof(victim.address)) == sizeof(victim.address);
}

// True when the victim's canary is intact. Ends the victim.
bool FinishVictim(Victim& victim)
{
    char go = 'g';
    char answer = '?';
    if (write(victim.toVictim, &go, 1) != 1
        || read(victim.fromVictim, &answer, 1) != 1)
        answer = '?';
    close(victim.toVictim);
    close(victim.fromVictim);
    waitpid(victim.pid, NULL, 0);
    return answer == 'I';
}

// The escalation: claim the victim's PID, then ask for thread info to be
// written to an address inside the victim.
void TestFakePid(bool expectVulnerable)
{
    Victim victim;
    if (!StartVictim(victim))
    {
        Check(false, "start the victim process");
        return;
    }

    int fd = Connect();
    if (fd < 0)
    {
        Check(false, "connect to the server socket");
        FinishVictim(victim);
        return;
    }

    intptr_t connectResult = ConnectAs(fd, victim.pid, victim.pid);
    intptr_t infoResult = Call(fd, SERVERCALL_ID_get_thread_info,
        victim.pid, (intptr_t)victim.address);
    close(fd);
    bool intact = FinishVictim(victim);

    printf("  connect as victim %d: %ld; get_thread_info: %ld\n",
        (int)victim.pid, (long)connectResult, (long)infoResult);

    if (expectVulnerable)
    {
        Check(connectResult == 0 && !intact,
            "upstream: connect with a fake PID is accepted and the victim's memory is overwritten");
    }
    else
    {
        Check(connectResult == B_NOT_ALLOWED, "connect with another process's PID is refused");
        Check(intact, "the victim's memory is unchanged");
    }
}

// A real PID with a TID that belongs to another process.
void TestFakeTid()
{
    Victim victim;
    if (!StartVictim(victim))
    {
        Check(false, "start the victim process");
        return;
    }
    int fd = Connect();
    intptr_t result = fd < 0 ? INTPTR_MIN : ConnectAs(fd, getpid(), victim.pid);
    if (fd >= 0)
        close(fd);
    FinishVictim(victim);
    Check(result == B_NOT_ALLOWED, "connect with this PID but another process's TID is refused");
}

// request_ack also names a PID and TID; it must get the same check.
void TestFakeRequestAck()
{
    Victim victim;
    if (!StartVictim(victim))
    {
        Check(false, "start the victim process");
        return;
    }
    int fd = Connect();
    intptr_t result = fd < 0 ? INTPTR_MIN
        : Call(fd, SERVERCALL_ID_request_ack, victim.pid, victim.pid);
    if (fd >= 0)
        close(fd);
    FinishVictim(victim);
    Check(result == B_NOT_ALLOWED, "request_ack with another process's PID is refused");
}

// The honest path still works without capabilities: connect as ourselves,
// name the server as our ptracer, and let it write into our own memory.
void TestHonestClient()
{
    int fd = Connect();
    if (fd < 0)
    {
        Check(false, "connect to the server socket");
        return;
    }
    pid_t tid = (pid_t)syscall(SYS_gettid);
    intptr_t connectResult = ConnectAs(fd, getpid(), tid);
    Check(connectResult == 0, "connect with our own PID and TID is accepted");

    intptr_t serverPid = Call(fd, SERVERCALL_ID_get_server_pid);
    Check(serverPid > 0, "get_server_pid returns a PID");
    if (serverPid > 0)
        prctl(PR_SET_PTRACER, (unsigned long)serverPid, 0, 0, 0);

    static unsigned char buffer[kCanarySize];
    memset(buffer, kCanary, sizeof(buffer));
    intptr_t infoResult = Call(fd, SERVERCALL_ID_get_thread_info, tid, (intptr_t)buffer);
    bool written = false;
    for (size_t i = 0; i < sizeof(buffer); ++i)
        written = written || buffer[i] != kCanary;
    Check(infoResult == 0 && written,
        "get_thread_info writes into our own memory without capabilities");

    // fork() names a child PID: a process that is not our child is refused.
    Victim victim;
    if (StartVictim(victim))
    {
        // The victim is our child, so use our parent instead: not a child.
        intptr_t forkResult = Call(fd, SERVERCALL_ID_fork, getppid());
        Check(forkResult == B_NOT_ALLOWED, "fork naming a process that is not our child is refused");
        FinishVictim(victim);
    }

    Call(fd, SERVERCALL_ID_disconnect);
    close(fd);
}

} // namespace

int main(int argc, char** argv)
{
    if (argc < 2)
    {
        fprintf(stderr, "usage: %s <socket path> [--expect-vulnerable]\n", argv[0]);
        return 2;
    }
    sSocketPath = argv[1];
    bool expectVulnerable = argc > 2 && strcmp(argv[2], "--expect-vulnerable") == 0;

    TestFakePid(expectVulnerable);
    if (!expectVulnerable)
    {
        TestFakeTid();
        TestFakeRequestAck();
        TestHonestClient();
    }

    printf("%s (%d failed)\n", sFailures == 0 ? "ALL PASSED" : "FAILURES", sFailures);
    return sFailures == 0 ? 0 : 1;
}
