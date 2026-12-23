#ifndef __LOADER_SERVERCALLS_H__
#define __LOADER_SERVERCALLS_H__

#include <cstdint>

bool loader_init_servercalls();
bool loader_init_kill_thread();

// A request handler's connection, used by the thread's servercalls while
// the handler runs, and what it replaced.
struct loader_hserver_saved_connection
{
    int socket;
    uint64_t calls;
};
loader_hserver_saved_connection loader_hserver_use_socket(int socket);
void loader_hserver_restore_socket(const loader_hserver_saved_connection& saved);

#define HYCLONE_SERVERCALL0(name) \
    intptr_t loader_hserver_call_##name();
#define HYCLONE_SERVERCALL1(name, arg1) \
    intptr_t loader_hserver_call_##name(arg1 a1);
#define HYCLONE_SERVERCALL2(name, arg1, arg2) \
    intptr_t loader_hserver_call_##name(arg1 a1, arg2 a2);
#define HYCLONE_SERVERCALL3(name, arg1, arg2, arg3) \
    intptr_t loader_hserver_call_##name(arg1 a1, arg2 a2, arg3 a3);
#define HYCLONE_SERVERCALL4(name, arg1, arg2, arg3, arg4) \
    intptr_t loader_hserver_call_##name(arg1 a1, arg2 a2, arg3 a3, arg4 a4);
#define HYCLONE_SERVERCALL5(name, arg1, arg2, arg3, arg4, arg5) \
    intptr_t loader_hserver_call_##name(arg1 a1, arg2 a2, arg3 a3, arg4 a4, arg5 a5);
#define HYCLONE_SERVERCALL6(name, arg1, arg2, arg3, arg4, arg5, arg6) \
    intptr_t loader_hserver_call_##name(arg1 a1, arg2 a2, arg3 a3, arg4 a4, arg5 a5, arg6 a6);

#include "servercall_defs.h"

#undef HYCLONE_SERVERCALL0
#undef HYCLONE_SERVERCALL1
#undef HYCLONE_SERVERCALL2
#undef HYCLONE_SERVERCALL3
#undef HYCLONE_SERVERCALL4
#undef HYCLONE_SERVERCALL5
#undef HYCLONE_SERVERCALL6


#endif // __LOADER_SERVERCALLS_H__