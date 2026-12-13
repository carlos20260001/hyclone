// What `xtask bindgen` binds into haiku-abi. Only headers that describe the
// guest ABI and the commpage; the allowlist in xtask/src/main.rs selects the
// items.
#include "haiku_errors.h"
#include "haiku_area.h"
#include "haiku_fcntl.h"
#include "extended_commpage.h"
#include "haiku_port.h"
#include "haiku_sem.h"
#include "haiku_thread.h"
#include "haiku_image.h"
#include "haiku_team.h"
#include "user_thread_defs.h"
#include "haiku_stat.h"
#include "haiku_fs_info.h"
#include "haiku_fs_attr.h"
