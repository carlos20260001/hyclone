#ifndef __SERVER_PREFIX_H__
#define __SERVER_PREFIX_H__

#include <string>

extern std::string gHaikuPrefix;

bool server_init_prefix();

// The per-user runtime directory (hyclone_paths.h): socket, shared memory and
// log. Kept open; everything inside it is reached with *at() calls that do not
// follow symlinks.
extern std::string gHycloneRuntimeDir;
extern int gHycloneRuntimeDirFd;

bool server_init_runtime_dir();

#endif // __SERVER_PREFIX_H__