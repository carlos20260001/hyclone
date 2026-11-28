#ifndef __SERVER_PEER_H__
#define __SERVER_PEER_H__

#include <cstdint>

// Peer authentication.
//
// The server never trusts a PID, TID, UID or GID that a client claims. The
// identity of every connection comes from the kernel when it is accepted
// (SO_PEERCRED, plus a pidfd for the connecting process), and every process
// the server reads, writes or signals is held through a pidfd.

struct ServerPeer
{
    int pid;
    int uid;
    int gid;
};

struct ServerProcessIds
{
    int uid;
    int gid;
    int euid;
    int egid;
};

enum class ServerAttachResult
{
    // The PID was not known; a handle was taken.
    kNew,
    // The PID is already held and still refers to the same, live process.
    kSame,
    // The PID was held, but that process has died; the old handle was
    // replaced. The caller must drop any state kept for the old process.
    kReplaced,
    kFailed,
};

// Called for every accepted connection. Returns false when the peer must be
// rejected (another user, or its credentials cannot be read); the caller then
// closes the connection.
bool server_peer_accept(intptr_t connId);
void server_peer_forget(intptr_t connId);
bool server_peer_get(intptr_t connId, ServerPeer& peer);

// True when tid is a live thread of the process behind connection connId.
bool server_peer_owns_thread(intptr_t connId, int tid);

// Real and effective IDs of a held process, read from the kernel.
bool server_peer_get_process_ids(int pid, ServerProcessIds& ids);

// Takes a handle on the process behind connection connId. pid must be the
// connection's peer.
ServerAttachResult server_process_attach(int pid, intptr_t connId);
// Takes a handle on pid only if it is a child of parentPid.
ServerAttachResult server_process_attach_child(int pid, int parentPid);
void server_process_detach(int pid);
// True when pid is held and that process is still alive.
bool server_process_is_alive(int pid);

#endif // __SERVER_PEER_H__
