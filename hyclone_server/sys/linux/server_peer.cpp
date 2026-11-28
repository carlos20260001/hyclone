#include <cerrno>
#include <csignal>
#include <cstdio>
#include <cstring>
#include <fstream>
#include <iostream>
#include <mutex>
#include <sstream>
#include <string>
#include <unordered_map>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

#include "server_peer.h"
#include "server_peer_native.h"

#ifndef SO_PEERPIDFD
#define SO_PEERPIDFD 77
#endif

namespace
{

struct PeerEntry
{
    ServerPeer peer;
    std::shared_ptr<PidFd> pidfd;
};

std::mutex sLock;
std::unordered_map<intptr_t, PeerEntry> sPeers;
std::unordered_map<int, std::shared_ptr<PidFd>> sProcesses;
bool sWarnedNoPeerPidFd = false;

int PidFdOpen(int pid)
{
    return (int)syscall(SYS_pidfd_open, pid, 0);
}

std::string ProcPath(int pid, const char* entry)
{
    return "/proc/" + std::to_string(pid) + "/" + entry;
}

// Field 4 of /proc/<pid>/stat. The command name in field 2 may contain spaces
// and parentheses, so parsing starts after the last ')'.
bool ReadParentPid(int pid, int& ppid)
{
    std::ifstream fin(ProcPath(pid, "stat"));
    std::string line;
    if (!std::getline(fin, line))
        return false;
    size_t end = line.rfind(')');
    if (end == std::string::npos)
        return false;
    std::istringstream rest(line.substr(end + 1));
    char state;
    if (!(rest >> state >> ppid))
        return false;
    return true;
}

bool ReadIds(int pid, ServerProcessIds& ids)
{
    std::ifstream fin(ProcPath(pid, "status"));
    std::string line;
    bool haveUid = false, haveGid = false;
    while (std::getline(fin, line))
    {
        int real, effective;
        if (sscanf(line.c_str(), "Uid: %d %d", &real, &effective) == 2)
        {
            ids.uid = real;
            ids.euid = effective;
            haveUid = true;
        }
        else if (sscanf(line.c_str(), "Gid: %d %d", &real, &effective) == 2)
        {
            ids.gid = real;
            ids.egid = effective;
            haveGid = true;
        }
    }
    return haveUid && haveGid;
}

ServerAttachResult Attach(int pid, std::shared_ptr<PidFd> pidfd)
{
    // Caller holds sLock.
    auto it = sProcesses.find(pid);
    if (it == sProcesses.end())
    {
        sProcesses.emplace(pid, std::move(pidfd));
        return ServerAttachResult::kNew;
    }
    // A PID cannot be reused while its process is alive, so a live handle for
    // the same PID refers to the same process.
    if (it->second->IsAlive())
    {
        return ServerAttachResult::kSame;
    }
    it->second = std::move(pidfd);
    return ServerAttachResult::kReplaced;
}

} // namespace

PidFd::~PidFd()
{
    if (_fd >= 0)
        close(_fd);
}

int PidFd::SendSignal(int sig) const
{
    return (int)syscall(SYS_pidfd_send_signal, _fd, sig, NULL, 0);
}

bool PidFd::IsAlive() const
{
    return SendSignal(0) == 0;
}

bool server_peer_accept(intptr_t connId)
{
    int fd = (int)connId;

    struct ucred cred;
    socklen_t credLength = sizeof(cred);
    if (getsockopt(fd, SOL_SOCKET, SO_PEERCRED, &cred, &credLength) != 0
        || credLength != sizeof(cred))
    {
        std::cerr << "Rejecting connection " << connId << ": no peer credentials: "
            << strerror(errno) << std::endl;
        return false;
    }

    if (cred.uid != getuid())
    {
        std::cerr << "Rejecting connection " << connId << " from uid " << cred.uid
            << ": this server belongs to uid " << getuid() << std::endl;
        return false;
    }

    int pidfd = -1;
    socklen_t pidfdLength = sizeof(pidfd);
    if (getsockopt(fd, SOL_SOCKET, SO_PEERPIDFD, &pidfd, &pidfdLength) != 0)
    {
        if (errno != ENOPROTOOPT)
        {
            std::cerr << "Rejecting connection " << connId << ": SO_PEERPIDFD: "
                << strerror(errno) << std::endl;
            return false;
        }
        // Kernels before 6.5. The process that connected could have exited
        // and its PID been reused before this point; the kernel's own ptrace
        // checks still limit the server to processes of its own user.
        if (!sWarnedNoPeerPidFd)
        {
            std::cerr << "warning: the kernel has no SO_PEERPIDFD; "
                "falling back to pidfd_open on the peer PID." << std::endl;
            sWarnedNoPeerPidFd = true;
        }
        pidfd = PidFdOpen(cred.pid);
        if (pidfd < 0)
        {
            std::cerr << "Rejecting connection " << connId << ": pidfd_open: "
                << strerror(errno) << std::endl;
            return false;
        }
    }

    std::lock_guard lock(sLock);
    sPeers.insert_or_assign(connId,
        PeerEntry{ ServerPeer{ cred.pid, (int)cred.uid, (int)cred.gid },
            std::make_shared<PidFd>(pidfd) });
    return true;
}

void server_peer_forget(intptr_t connId)
{
    std::lock_guard lock(sLock);
    sPeers.erase(connId);
}

bool server_peer_get(intptr_t connId, ServerPeer& peer)
{
    std::lock_guard lock(sLock);
    auto it = sPeers.find(connId);
    if (it == sPeers.end())
        return false;
    peer = it->second.peer;
    return true;
}

bool server_peer_owns_thread(intptr_t connId, int tid)
{
    if (tid <= 0)
        return false;

    std::shared_ptr<PidFd> handle;
    int pid;
    {
        std::lock_guard lock(sLock);
        auto it = sPeers.find(connId);
        if (it == sPeers.end())
            return false;
        handle = it->second.pidfd;
        pid = it->second.peer.pid;
    }

    struct stat st;
    std::string taskPath = ProcPath(pid, "task/") + std::to_string(tid);
    if (stat(taskPath.c_str(), &st) != 0)
        return false;

    // The task directory belonged to the peer if the peer is still alive:
    // its PID cannot have been reused in the meantime.
    return handle->IsAlive();
}

bool server_peer_get_process_ids(int pid, ServerProcessIds& ids)
{
    auto handle = server_process_handle(pid);
    if (!handle)
        return false;
    if (!ReadIds(pid, ids))
        return false;
    return handle->IsAlive();
}

ServerAttachResult server_process_attach(int pid, intptr_t connId)
{
    std::lock_guard lock(sLock);
    auto it = sPeers.find(connId);
    if (it == sPeers.end() || it->second.peer.pid != pid)
        return ServerAttachResult::kFailed;
    if (!it->second.pidfd->IsAlive())
        return ServerAttachResult::kFailed;
    return Attach(pid, it->second.pidfd);
}

ServerAttachResult server_process_attach_child(int pid, int parentPid)
{
    if (pid <= 0)
        return ServerAttachResult::kFailed;

    int fd = PidFdOpen(pid);
    if (fd < 0)
        return ServerAttachResult::kFailed;
    auto pidfd = std::make_shared<PidFd>(fd);

    // Checked after taking the handle: if pid is still alive now, the parent
    // that was read belongs to the process the handle refers to.
    int ppid;
    if (!ReadParentPid(pid, ppid) || ppid != parentPid || !pidfd->IsAlive())
    {
        std::cerr << "Refusing to register " << pid << " as a child of "
            << parentPid << std::endl;
        return ServerAttachResult::kFailed;
    }

    std::lock_guard lock(sLock);
    return Attach(pid, std::move(pidfd));
}

void server_process_detach(int pid)
{
    std::lock_guard lock(sLock);
    sProcesses.erase(pid);
}

std::shared_ptr<PidFd> server_process_handle(int pid)
{
    std::lock_guard lock(sLock);
    auto it = sProcesses.find(pid);
    if (it == sProcesses.end() || !it->second->IsAlive())
        return nullptr;
    return it->second;
}

bool server_process_is_alive(int pid)
{
    return server_process_handle(pid) != nullptr;
}
