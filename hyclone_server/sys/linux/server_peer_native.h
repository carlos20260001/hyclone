#ifndef __SERVER_PEER_NATIVE_H__
#define __SERVER_PEER_NATIVE_H__

#include <memory>

// Linux-only access to the process handles kept by server_peer.cpp.

class PidFd
{
private:
    int _fd;

public:
    explicit PidFd(int fd) : _fd(fd) { }
    ~PidFd();
    PidFd(const PidFd&) = delete;
    PidFd& operator=(const PidFd&) = delete;

    int Get() const { return _fd; }
    bool IsAlive() const;
    int SendSignal(int sig) const;
};

// The handle held for pid, or nullptr when pid is not held or has died.
std::shared_ptr<PidFd> server_process_handle(int pid);

#endif // __SERVER_PEER_NATIVE_H__
