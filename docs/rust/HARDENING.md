# Hardening the ported features: security and deadlock phases

Every port step (R2a–R2g, R3, R4) is followed by two phases before its
files pass the C → R0 gate of [REMOVAL.md](REMOVAL.md):

- **S (security polishing):** the step's attack surface is listed, every
  guest-controlled value is bounded, and hostile clients are tested.
- **D (deadlock detection):** the step's locks and waits are listed, their
  order is written down and checked, and tests prove the blocking calls
  cannot wedge the server.

The port itself aims at parity with the C++ server (ARCHITECTURE.md §15,
§18). The S and D phases are where the Rust server goes beyond it; each
change in behaviour is recorded as a parity difference, as in §18.

This file is the plan and the tracker: the common checklists, the tooling,
then one section per step with what is known so far. Update a step's
section in the commit that closes an item.

## Who the attacker is

The server runs as the user, one per user (ARCHITECTURE.md §5). A peer is
admitted only if the kernel says it runs as that user (`hyclone-auth`).
So the attacker is not another user; it is:

1. **A hostile or broken guest program** in the user's prefix: it may send
   any servercall with any arguments, in any order, from many threads, and
   die at any moment.
2. **A guest program attacking another guest program** through the server:
   squatting a well-known port name, deleting or stealing another team's
   objects, flooding a queue another team reads.
3. **A guest program using the server as a deputy** against the host:
   reaching host files outside the prefix, or making the server use
   unbounded memory, threads or descriptors (which hurts every guest and
   the desktop).

Threats from other users are the phase 1 security suite's
(`tests/security/`), which every step keeps passing.

## The S checklist (every step)

- [ ] **Inventory:** every servercall of the step, each argument marked
      guest-controlled or not, and what it can make the server allocate,
      wait for, or touch.
- [ ] **Bounds before allocation:** every length, count and size checked
      against a limit before memory is reserved (as R2a's 256 KiB message
      cap and 31-byte name read).
- [ ] **Totals:** per-team limits for objects and queued bytes, so one team
      cannot exhaust the server; the limits follow the system's own where
      it has them, and are listed.
- [ ] **Permissions:** who may delete, change or take over each object,
      compared with the system's rules and the C++ server's; differences
      decided and recorded.
- [ ] **No panic on guest input:** no indexing, `unwrap` or arithmetic a
      guest value can break (`panic = "abort"` would kill the server for
      every guest).
- [ ] **Fuzzing:** a target that feeds arbitrary servercalls of the step to
      the dispatcher, with the caller's memory simulated (see tooling).
- [ ] **Hostile-client tests:** each attack the inventory finds, as a test
      that fails if the attack works.
- [ ] **`unsafe` audit:** every new `unsafe` block's SAFETY comment
      re-checked by someone (or a subagent) other than its author.
- [ ] **Rust rules:** the step's code reviewed against
      [rust-rules.md](rust-rules.md) (one file per rule, each with what
      not to do and what to do instead).

- [ ] **Bounded logging** (from R2g; ANTIPATTERNS.md pass 33): every log
      call of the step listed with what triggers it. Nothing a guest can
      trigger per call, per message, per notification or per failed retry
      logs unconditionally: it goes through a `RateLimit` (a burst, then a
      few per window, the dropped count reported) or is removed. A loop
      or periodic check (accept loop, reaper, delivery and inotify
      threads, retries, a wait for exec, launch_daemon supervision) logs a
      condition once when it appears and once when it clears (a
      `Condition`), never on each pass. A repeated message is written once
      per run (`Repeats`). No message shows guest-controlled bytes or
      paths unbounded (`shown`: truncated, non-printable bytes escaped).
      Nothing carries over between runs: a restarted server or a
      re-exec'd guest re-emits nothing about earlier state, and nothing
      the server writes into the prefix grows across runs. The soak run
      reports the log's growth in bytes a minute.
      **Where and how it writes:** the server logs to its standard error
      stream only (under systemd, journald stores, rate-limits, caps and
      batches it), detached or not; it keeps no log file (the C++ server
      wrote `server.log` when detached). In a container, set a log size
      limit (Docker's default `json-file` driver has none). No `fsync`,
      `fdatasync`, `O_SYNC` or `sync_*` per message or small write: sync
      only data that must survive power loss, in batches (the server has
      none: grep finds no sync call in its crates). State files are
      written only when their content changes (compare first: identical
      bytes still dirty the data and times, and a chmod to the same mode
      the change time), with an end-to-end restart test
      (`tests/guest/restart.sh`: inode, mtime and ctime of every entry of
      the prefix unchanged by a restart, outside the system's own writes,
      each cited from its source) and a unit test. Scratch
      data goes on tmpfs (`shm/`, `ramfs/` in the runtime directory). The
      server has no debug or trace output of its own; guests' debug output
      is rate-limited and deduplicated.

## The D checklist (every step)

- [ ] **Lock inventory:** every mutex, condition variable, worker-slot
      wait and blocking system call the step adds, in the module's
      documentation.
- [ ] **Order:** the order in which locks may be held together, written in
      the module documentation, and every nesting checked against it.
- [ ] **No lock across a wait:** no registry or server lock held while
      waiting on a condition variable, a worker slot, a guest's memory, a
      socket or another process (antipattern pass 15).
- [ ] **One-slot tests:** each blocking call tested on a server with one
      worker slot, where the call that would release it must still run.
- [ ] **Stress test:** many connections doing the step's calls at random
      for a fixed time under a watchdog; it fails if any call takes longer
      than the watchdog allows, and names the calls still running.
- [ ] **Independent audit:** a subagent re-derives the lock graph and the
      races from the code alone, without the author's reasoning.
- [ ] **Teardown races:** a team dying (or a connection closing) at each
      point of each call: nothing left behind, nobody left waiting.
- [ ] **Rust rules:** the concurrency rules of
      [rust-rules.md](rust-rules.md) checked against the step's locks and
      waits.

## Tooling to build

In the order they are needed:

1. **One-slot harness** (R2a): `Server::new(1)` in the socket tests; a
   blocked call must hand its slot to the call that wakes it.
2. **Stress harness with a watchdog** (R2a): N client threads, a random
   call sequence from a seed, a time limit; on a stall, it prints the seed
   and each connection's last call, so the run can be replayed.
3. **Call watchdog in the server** (R2a, debug builds): each connection
   records its current servercall and start time; a thread logs calls
   running longer than a threshold. Waits that are meant to be long
   (`acquire_sem` with no timeout) are marked, so only unexpected ones
   are reported.
4. **Debug lock ranks** (R2b, when a third registry appears): a thin
   wrapper over `std::sync::Mutex` that, in debug builds, asserts the
   documented order per thread. No new dependency; the wrapper compiles
   to the plain mutex in release builds.
5. **Servercall fuzz target** (R2a S-phase): dispatches arbitrary calls
   against a simulated guest memory (a `ProcessHandle` stand-in behind a
   trait), so the fuzzer explores arguments and sequences without a real
   process. **Done** (2026-12-18): `fuzz/fuzz_targets/servercalls.rs` over
   `hyclone_server_core::fuzzing::Servercalls`. The seam is the core's
   `guest` module: in the server, its `Peer`, `Guests` and `Process` are
   `hyclone-auth`'s types themselves; only `cfg(test)` and `cfg(fuzzing)`
   builds add simulated processes (memory a byte vector, `EFAULT` outside
   it), and a server for them cuts every wait short. The server binary
   refuses to compile with `cfg(fuzzing)` and asserts at compile time that
   its core has no simulated guests. Three processes (one a child known
   through `fork`), six connection slots, process death, pid reuse,
   connections ending and threads answering requests; after each input,
   nothing may be left (teams, connections, objects, areas, shared files,
   I/O contexts, requests). Left out only when they would wait for ever:
   `receive_data`, `send_data` to a full mailbox, `wait_for_resume` while
   suspended, `wait_for_fork_unlock` before the unlock. First run, 10
   minutes: 572 282 inputs, no crash, leak or hang (fuzz/README.md).
6. **Thread dumps on guest-test timeouts** (R2g): when an end-to-end test
   times out, `gdb -batch -p <server> -ex "thread apply all bt"` is saved
   with the logs.
7. **Model checking of the kernel objects** (done 2026-12-18): `loom`
   0.7.3 over `Port`, `Semaphore`, `Workers`, `ThreadEvents` and
   `TeamEvents`, in `hyclone-kernel/src/models.rs`; run with
   `tools/run-checks.sh loom`. `hyclone-kernel/src/sync.rs` gives the
   standard library's types in every build except the crate's own test
   build with `--cfg loom`, so the server is unchanged; loom is a
   development dependency, vendored. Each model runs with one or two
   worker slots and joins every waiter, so loom fails it on a deadlock
   (pass 15's rule included: a waiter gives its slot back and never holds
   the object's lock while it takes the slot again), a lost wake-up, or a
   deletion that leaves a waiter behind. Bound: 3 preemptions per run by
   default (`LOOM_MAX_PREEMPTIONS` overrides). Not checked by loom: waits
   with a deadline (its `wait_timeout` never times out and `Instant` is the
   real clock, so only `Timeout::Never` and `Timeout::Immediate` are
   modelled), spurious wake-ups, and the server's registries and sockets
   above these objects (ThreadSanitizer and the stress tests cover those).
   Its first run found antipattern pass 31's lost reply. The 14 models
   take under 3 s at that bound, 7 minutes at 5.

## R2a: ports and semaphores

Port done 2026-12-12 (ARCHITECTURE.md §18). Phases open.

**S items**

- [ ] Totals: the C++ server has no limit on ports, semaphores, or queued
      bytes. One port can hold 4096 × 256 KiB = 1 GiB, and a team can make
      ports until ids run out. Add per-team limits on objects and on
      queued bytes per port and per team (the system's port and
      semaphore table sizes are the reference).
- [ ] Name squatting: `find_port` gives the lowest id with a name, so a
      team that starts early can register a name a system server uses and
      receive its clients' messages. Decide whether names under the
      system's prefixes are reserved for the teams the launch daemon
      starts, or whether this stays (all guests run as one user).
- [ ] `delete_port` and `set_port_owner` need no ownership (parity with the
      C++ server and the system for user ports). Record the decision; at
      least refuse moving a port to a team that is exiting (done) and
      deleting the ports of the launch daemon's servers, if names are
      reserved.
- [ ] A guest can make `read_port_etc` lose a message by passing a bad
      buffer (taken first, copied after). Parity; check whether the system
      keeps the message, and match it.
- [x] Fuzz target for the 20 calls (tooling item 5):
      `servercalls`, first 10-minute run clean.
- [ ] Hostile tests: a flood of creates, a full port of 256 KiB messages,
      a team deleting another's port while it reads, a dying team mid
      `write_port_etc`.

**D items**

- [x] Lock order documented (`ipc.rs`): teams → objects → object state;
      no registry lock across a wait.
- [x] One-slot test for semaphores and ports
      (`one_worker_slot_does_not_wedge`).
- [x] Team incarnations (2026-12-12): `disconnect` removed the team, then deletes its
      objects without the teams lock. If the same process connects a new
      thread in between, the team is created again and may create objects
      that the old team's sweep then deleted. Each team now has an
      incarnation, and connect, disconnect, fork and the dead-process
      sweep run under the teams lock from start to end (teams → registry,
      connections, objects), so a team and its objects go together.
- [ ] Stress harness with watchdog (tooling items 2 and 3).
- [x] Independent audit of `ipc.rs` (2026-12-12, a subagent working from
      the code alone). No lock cycle: the nestings are objects → object,
      teams → port (`set_port_owner`), object → worker slot (given back
      under the object's lock, which loses no wakeup); no lock is held
      while a slot is retaken or across guest memory I/O. No panic from
      guest input. Its findings are the items below.
- [x] **Stale disconnect (high), fixed 2026-12-12.** `disconnect` finds the team by thread id
      alone. A client blocked forever (e.g. `acquire_sem` with no timeout)
      is not noticed when it dies, since the socket is read only between
      calls. If its PID is reused, `connect` builds the new team; when the
      old call finally returns, its disconnect removes the *new* team with
      its objects. Without reuse, the dead client still holds a thread and
      a connection place. Fixed: a connection records its team's
      incarnation and its disconnect touches only that team (test
      `a_stale_disconnect_leaves_the_pids_new_team_alone`, which fails
      without the check).
- [x] **A dead client's blocking wait is not cancelled.** Its server thread
      and connection place stay until the wait ends (forever for
      `acquire_sem` with no timeout). Fixed (branch `kernel-gaps`,
      ARCHITECTURE.md §25): removing a team (the reaper's sweep, connect's
      sweep, the last disconnect) closes the calls of every connection of
      the team once the locks are released, which interrupts every
      interruptible wait as a kill, now and for any later call; the
      waits nothing interrupts end with the team (fork unlock, exec) or at
      their timeout (requests, 10 s). Tests `tests/dead_guests.rs` (a
      killed child's `wait_for_objects` on a pipe's write end, and its
      `acquire_sem`; both fail without the fix).
- [x] **Concurrent connects after a stale entry (medium), fixed
      2026-12-12** by the serialized bookkeeping above. Two threads
      of a new process that both see the old, dead team can each forget
      it; the second wipes the first's fresh team, objects and pidfd. The
      same window lay between the sweep and its removals.
- [ ] **Guest memory I/O holds a worker slot (medium).** `process_vm_readv`
      can block on a guest page backed by `userfaultfd` or FUSE; enough
      such calls hold every slot. Give the slot back around guest I/O, or
      bound it.
- [x] `add_thread`'s refusal was ignored in `connect` (low): a thread
      that connects again (a new image after `exec`) now supersedes its
      old connection, whose end no longer touches the team; a tid filed
      under another team is refused (test
      `a_thread_that_reconnects_keeps_its_team`).
- [ ] `set_port_owner` on a port deleted meanwhile returns `B_OK` (low);
      an immediate read of a deleted port returns `B_WOULD_BLOCK`, not
      `B_BAD_PORT_ID` (low, in `hyclone-kernel`).
- [ ] Walks under the objects lock are O(objects) (`next_port_of`,
      `take_team`, `IdTable::add` after wrap-around); bounded once the
      per-team totals (S items) exist.

## R2b: areas and shared memory

Port done 2026-12-12 (ARCHITECTURE.md §19). Phases partly done.

**S items**

- [x] Inventory (`area.rs` module documentation): 13 calls. Guest-controlled:
      every id, address, size, protection, lock, mapping, offset, buffer
      address and capacity, the descriptor number of `share_area`, the
      area description of `register_area` (read whole, 88 bytes). What a
      call can make the server do: allocate a record (`register_area`,
      splits, `fork`), create and size a file in `shm/` (`share_area`),
      copy one (`fork`), hold a guest's descriptor (`share_area` with a
      descriptor), remove files (any call that drops an area's last
      reference). No call allocates by a guest size: paths are the
      server's own, and the copy buffer is a fixed 64 KiB.
- [x] Bounds before allocation: 65536 areas per team, 2²⁰ in total, 4096
      held descriptors, each checked before the record or file is made
      (splits are counted whole first; `B_NO_MEMORY` with nothing
      changed). An area's end must fit in an address. A shared file's
      size is the area's, set with `ftruncate` (sparse: no memory until
      the guest writes through its own mapping, which counts against the
      guest).
- [x] Sparse copies: a forked child's copy keeps holes
      (`SEEK_DATA`/`SEEK_HOLE`), so a huge, mostly empty cloneable area
      cannot make the server write gigabytes of zeros (test
      `a_copy_keeps_data_and_holes`).
- [x] Permissions compared with the C++ server: only the owner may
      unregister, resize, protect, unmap, lock, share or transfer its
      areas (C++: the same, except `share_area`, which took any team's
      area: now refused). `get_shared_area_path` of another team's area
      needs `B_CLONEABLE_AREA` (C++: any). `get_area_info` and
      `get_next_area_info` describe any team's areas (parity; the system
      allows it too).
- [x] No host file mapped as an area by the server: the server never
      maps memory. It only opens files it created in `shm/` (by name,
      `O_NOFOLLOW`, relative to the directory's descriptor; names are area
      ids), and the guest's own descriptors through `pidfd_getfd`, which
      the kernel allows only for a process the server may trace. Nothing
      is opened by a guest-supplied path.
- [x] Descriptors to clients: none are passed (`SCM_RIGHTS` is not used;
      the protocol passes paths). The R2b plan's sealing item does not
      apply while that holds.
- [x] No panic on guest input: no indexing or unchecked arithmetic on
      guest values (ranges use checked or saturating arithmetic; pieces
      are cut inside ranges already checked to overlap).
- [ ] `resize_area` and shrinking memory other teams map: the server only
      records the new size (parity); the guest resizes its own mapping.
      The shared file keeps its size, so a clone never loses pages it
      mapped. Decide whether the file should follow (the system resizes
      the area's cache for every mapping).
- [ ] Per-team total of shared bytes: the files live in the user's tmpfs
      and count against it, as the C++ server's; no per-team cap yet.
- [ ] Squatting `shm/` names: a guest (same user) can create a file named
      after a future area id in `shm/`, making that area's `share_area`
      fail with `B_NO_MEMORY` (O_EXCL). Parity with the C++ server; the
      system has no such namespace. Could be closed with an `O_TMPFILE` +
      `linkat` or a random name.
- [x] Fuzz target for the 13 calls (tooling item 5):
      `servercalls`, first 10-minute run clean.
- [x] Differential tests against the C++ server: the socket-level
      harness (`tests/differential_areas.rs`, ARCHITECTURE.md §19), 127
      steps, every difference a documented one (2026-12-13). It found a
      C++ bug now listed in §19 (`transfer_area` never refuses an
      unreadable address). S4's guest area tests wait for S4.
- [ ] `unsafe` audit by a second reader: `sys::open_file_at`,
      `sys::may_open`, `sys::next_data`, `PidFd::get_fd`.

**D items**

- [x] Lock inventory and order (`area.rs` module documentation): one new
      mutex, `Server::areas`. Order teams → areas; never held with the
      objects lock (`remove_team_locked` takes and releases them one after
      the other); not held across guest memory I/O, file creation,
      `ftruncate`, copy or unlink (`share_area` looks the area up, creates
      the file unlocked, writes the path, then looks the area up again;
      removals run when `Released` drops, after the locks).
- [x] No blocking call: no area call waits on another call, so no worker
      slot is given back and no one-slot test is needed. `fork`'s file
      copy holds its slot while it copies (bounded by the data the guest
      wrote).
- [x] Teardown: a team removed while it registers an area cannot leave
      the area behind (registration under the teams lock); one removed
      while `share_area` creates a file has the file removed when the area
      is not found again (`share_new_file`); a forked child removed before
      its copies are attached has them removed (`finish_fork`). Tested:
      `a_team_that_leaves_takes_its_areas_and_files` and the kernel tests.
- [ ] Debug lock ranks (tooling 4): not built yet. With three registries
      and the areas lock a leaf, a rank check would assert teams (1) →
      objects (2) and teams (1) → areas (2), objects and areas never
      together.
- [ ] Stress harness with watchdog (tooling 2 and 3), with area calls in
      the mix.
- [ ] Independent audit of `area.rs` and `hyclone-kernel/src/area.rs`
      (a subagent working from the code alone).
- [ ] Walks under the areas lock are O(team's areas) (`area_for`,
      `next_by_address`, splits); bounded by the per-team limit.

## R2c: images, teams, threads

Port done 2026-12-12 (ARCHITECTURE.md §20). S and D phases partly done.

**Inventory** (every argument guest-controlled unless noted):
`register_image` (an address and a size, which must be the structure's:
reads 1136 bytes), `get_image_info`/`get_next_image_info` (ids, a cookie
address, an output address and size), `unregister_image`,
`image_relocated` (an id), `notify_loading_app` (a status),
`wait_for_app_load` (a team id: waits up to 3 s), `exec` (a flag),
`wait_for_fork_unlock` (waits for the parent's `fork`),
`register_team_info`/`get_team_info`/`get_next_team_info` (addresses, a
team id: reads `/proc/<team>`), `register_thread_info` (reads 104 bytes),
`get_next_thread_info`, `rename_thread` (a name and length),
`set_thread_priority` (a thread id and priority: `sched_setscheduler` on
a registered guest thread), `suspend_thread`/`resume_thread`/
`wait_for_resume`, `register_user_thread` (an address the server later
reads and writes), `block_thread` (flags, timeout), `unblock_thread` (a
thread id and a status the server writes into that thread's team),
`send_data` (a buffer and length the server copies and holds),
`receive_data`.

**S items**

- [x] Identity: the caller's team and thread are its connection's, from
      the kernel; `register_team_info` and `register_thread_info` must
      name the caller (`B_NOT_ALLOWED` otherwise, tested); `fork` only
      registers a real child (phase 1). `spawn` is the loader's `fork` +
      `exec`, so it goes through `fork`'s check.
- [x] Bounds before allocation: `send_data` refuses more than 64 KiB
      before reading; names are read only as far as kept (31 bytes);
      the image and info structures are read only at their exact size;
      a team holds at most 16 384 images; app-load notifications are one
      per team and expire after 3 s.
- [x] Image paths are recorded, never opened.
- [x] No panic on guest input: slices are cut with `min`, the
      `wait_status` address is a wrapping add (a bad one only fails the
      guest I/O), counts saturate.
- [x] Hostile-client tests for the errors: bad addresses, wrong sizes,
      oversized `send_data`, claims for another team or thread, unknown
      ids.
- [ ] Totals: senders waiting on a full mailbox each hold their buffer
      (up to 64 KiB × connections). Read the buffer after the mailbox is
      free, or bound per team.
- [ ] Permissions (parity, to decide): any team may rename, resume or
      unblock any thread and set its priority. `unblock_thread` makes the
      server write a guest-chosen status into the target team's
      `user_thread`; the system confines some of these to the caller's
      team.
- [ ] `set_thread_priority` acts on a tid: there is no pidfd form of
      `sched_setscheduler`. Since the thread table keeps each thread's
      pidfd (architecture-thread-end-fix.md, M3), a thread that has ended
      is refused (`B_BAD_THREAD_ID`) before the call, so a stale record no
      longer reschedules the thread that reused its tid
      (`tests/thread_table.rs`); a thread that ends between that check and
      the call still leaves a window of one system call, in which the tid
      names another thread only if Linux's tid cycle (`pid_max`) wraps.
      A request that has the thread set its own policy would close it;
      not done, as it would make the call wait on the target's handler
      (up to the request timeout for a stopped, suspended or masked
      thread), which the kernel's `thread_set_thread_priority` does not
      (`team_calls.rs`, `set_thread_priority`).
- [ ] `kill_team`/`kill_thread`: no servercall in either server; when S3
      adds them, only the caller's own teams under the system's rules.
- [x] Fuzz target for the 24 calls (tooling item 5):
      `servercalls`, first 10-minute run clean.
- [x] Differential tests against the C++ server: the socket-level
      harness (`tests/differential_teams.rs`, ARCHITECTURE.md §20), 129
      steps over the 24 calls, wake-ups across connections and the
      `exec` and `fork` hand-offs, every difference a documented one
      (2026-12-13).
- [ ] Pending guest writes across `exec` (antipattern pass 26,
      accepted): the server could drop them when it learns of an `exec`.

**D items**

- [x] Lock inventory and order documented (`team_calls.rs`, `image.rs`):
      teams → objects → object state, with each thread's and team's
      events at the object-state level; `AppLoads` is its own leaf.
- [x] No registry lock across a wait: every wait clones the events out
      and waits with the slot given back.
- [x] One-slot tests: `wait_for_resume`, `receive_data`, a full
      `send_data`, `block_thread`, `wait_for_app_load`, a `connect`
      during `exec` (`tests/teams.rs`); `wait_for_fork_unlock` and every
      thread wait in `a_removed_team_wakes_every_waiter_and_drops_its_images`.
- [x] Waits are woken by team removal (and thread removal): tested.
- [x] PID reuse: guest memory goes through the registry's pidfds
      (`unblock_thread` writes the target team through its handle).
- [ ] `block_thread`/`unblock_thread` do guest memory I/O under the
      target thread's events lock (as the system does, so an unblock
      cannot slip between the check and the wait). A guest whose
      `user_thread` page blocks (`userfaultfd`) stalls the unblockers of
      that thread, each holding a worker slot. Same class as R2a's
      "guest memory I/O holds a worker slot".
- [x] A dead client's wait (`wait_for_resume`, `receive_data`,
      `block_thread` with no timeout) ends only when its team is removed,
      which needs its own connection to end: fixed (branch `kernel-gaps`):
      the reaper's sweep removes the dead team and ends its calls as
      killed (R2a's dead-client item, `tests/dead_guests.rs`).
- [ ] Stress harness with watchdog (tooling items 2 and 3).
- [ ] Independent audit of `image.rs`, `team_calls.rs` and the kernel
      events.

## R2d: server-to-client requests

**S:** a request is only answered by the thread it was sent to (the
`request_ack` claim check, as `connect`); reply sizes bounded; signals
sent with `pidfd_send_signal` to held processes only.

**D:** the first place the server waits *for a client*. Every such wait
has a timeout, holds no lock, and is cancelled when the client's team
goes. The cycle to rule out: the server waits for client thread A, which
is itself blocked in a servercall that waits for the server's reply. A
test makes exactly that happen.

**Stops** (`suspend_thread` of another thread, `hyclone_proto::stop`):
the server sends the request signal with a queued value (`SI_QUEUE`)
through the target thread's handle, to registered guest threads only,
after the kernel's permission check (`thread.cpp:thread_send_signal`).
The loader cannot tell who queued a stop: `si_pid` and `si_uid` are what
the sender wrote (`rt_sigqueueinfo` lets a process set them, as long as
`si_code` is negative), so any process of the same host user can forge a
stop, or a continue, for a guest thread. It gains nothing: Linux already
lets such a process `SIGSTOP` or `SIGKILL` the whole guest process, or
trace it. A forged stop costs no more than one wait in the handler, since
stops during a wait are recorded, not stacked
(`hyclone_proto::stop::Stops`); a forged continue only ends a stop early.

Status (2026-12-13, ARCHITECTURE.md §21):

**S items**

- [x] Inventory: `request_ack(pid, tid)` (both guest-controlled, checked
      against the kernel's peer and its threads), `request_read(address)`
      (guest address, written through the registry's handle),
      `request_reply(result)` (any word: `transfer_area` accepts only an
      error status or an area of the target's team, and an id that fits
      32 bits). A request costs the server one pending record per target
      thread and one table entry per acknowledging connection (removed on
      reply or disconnect).
- [x] Answered only through the connection that acknowledged the
      request, which only a thread of the target's process can do; a
      ticket keeps a late handler from answering a later request; an
      established connection cannot acknowledge.
- [x] Bounds before allocation: requests are built by the server and
      capped at `MAX_REQUEST_SIZE` (256 bytes); the reply is one word;
      nothing is allocated from a guest size.
- [x] Signals: only through the thread pidfd the thread's record keeps,
      taken by its `connect` claim check against the peer's process; an
      ended thread (pidfd readable) is gone from the table
      (`B_BAD_THREAD_ID`), and a reused tid is never reached through a
      stale record (architecture-thread-end-fix.md, M3;
      `tests/thread_table.rs`). Kernels before 6.9 keep the tid, checked
      against the process at each use, then `tgkill`, with the residual
      window of a pid reused between the check and the call.
- [x] No panic on guest input: conversions are `try_from`; no indexing
      by guest values.
- [x] Hostile-client tests: claims of another process or thread, an
      established connection acknowledging, read/reply without an
      acknowledgement, a second answer, a bad read address, bad answers
      (`tests/requests.rs`).
- [ ] Any team may send a transfer request to any thread (parity with
      the C++ server and the system, where `transfer_area` names any
      team); the target's loader does the clone, so a hostile sender can
      make another team map one of its shared areas. Decide whether to
      restrict it to teams that agreed (the system has no such check).
- [x] Fuzz target for the three calls (tooling item 5):
      `servercalls`, first 10-minute run clean.
- [ ] `unsafe` audit of `PidFd::send_thread_signal` by a second reader.

**D items**

- [x] Lock inventory (`requests.rs`, `events.rs`): the thread's events
      lock (the request state lives there) and the `Requests` table, each
      a leaf, never held together, nor across the signal, guest memory
      I/O or a wait.
- [x] Every wait for a client has a timeout (`REQUEST_TIMEOUT`, 10 s),
      gives its worker slot back, and ends when the target thread or team
      goes, or when the acknowledging connection closes unanswered.
- [x] The cycle: a thread answering the request its own pending call
      sent, and a thread answering while blocked in `receive_data`, both
      on a one-slot server (`tests/requests.rs`).
- [x] One-slot tests: every test of `tests/requests.rs` runs on a
      one-slot server; the timeout test checks a call is served while a
      requester waits.
- [x] The dead client: a target process killed while the server waits
      ends the wait (its socket closes, its team goes).
- [x] A target process that dies while a forked child still holds its
      socket is only noticed at the timeout (the R2a item "watch the
      socket or pidfd during waits"): the reaper's sweep now ends the
      dead team's calls (see R2a's dead-client item).
- [ ] Stress harness with watchdog (tooling items 2 and 3).
- [ ] Independent audit of `requests.rs` and the request state in
      `events.rs`.

**Interruptible waits (§25, branch `kernel-gaps`, 2026-12-21)**, which
touch R2d's client waits:

- [x] Inventory: `interrupt_call(pid, tid, call, kill)` (all
      guest-controlled; pid and tid checked as `connect`'s claim, the
      call number only compared, never used to allocate), `kill_thread(tid)`
      (checked as `thread_send_signal`; the signal goes through the
      target's pidfd), `wait_for_objects(infos, count, flags, timeout)`
      (count bounded before allocation: 4096 entries, 1024 descriptors).
- [x] An interruption reaches only the claimed thread's own primary
      connection and only the call it names; a late or stale one is
      dropped (tickets, as requests have).
- [x] Locks: `Calls` and `Selection` are leaves under an object's lock;
      the interrupter wakes the object with no lock of its own held; no
      wait holds a lock; every interruptible wait gives its slot back
      (one-slot socket tests `tests/interrupts.rs`,
      `tests/wait_objects.rs`; six loom models).
- [x] A request handler that borrows the thread's connection keeps the
      call count with the socket, so an interruption never names a
      handler's call. The server's own waits for a client (requests) are
      not interruptible: they keep their timeout.
- [x] Fuzz driver: the new calls, and simulated threads answering a kill
      with `interrupt_call`; seed `interrupts`.
- [x] Logging: no new log call; refused claims go through the existing
      rate limit.
- [ ] A guest handler that makes a servercall while its thread is blocked
      in one still shares the primary connection (recorded in §25).

## R2e: VFS, `hpkgvfs`, `packagefs`

Ported (ARCHITECTURE.md §22, §22b): resolution, the host-backed file
systems, the file-system servercalls, the emulated attributes, `hpkgvfs`,
package extraction, the package ioctls, packagefs `mount`, `ramfs`
volumes and `get_extended_team_info`. Open items below.

**Inventory** (every argument guest-controlled): paths, names and mount
arguments (address and length), descriptor numbers, the stat and
attribute-info structures, a dirent and its size, attribute data, sizes
and positions, buffer addresses and capacities. What they can make the
server do: resolve paths (host `openat2` walks, `readlink`), stat, chmod,
chown, truncate and set times of host files, create and write attribute
files, mount host directories (`systemfs`, `packagefs`) and bind VFS
paths, and hold per-team records and entry refs. Since §22b also:
**package files** (in `packages/`, which guests fill: every byte
untrusted) that the server reads and writes out into the prefix, `ioctl`
buffers (size, item counts, name pointers into the request), the
activation changes that make the server extract or remove packages, and
`get_extended_team_info`'s buffer and size pointer.

**S items**

- [x] No escape from a mount: host trees walked from their root
      descriptor with `openat2` (`RESOLVE_BENEATH`, `RESOLVE_NO_SYMLINKS`,
      `RESOLVE_NO_MAGICLINKS`), one component of a normal path at a time;
      symlinks followed in the VFS; nodes changed through their own
      descriptors. Tested: absolute, relative and directory symlinks to a
      host file outside the prefix, `..`, `/dev/fd`, `/proc/self/root`,
      a final symlink whose target must stay untouched.
- [x] Bounds before allocation: paths, names and mount arguments 4096
      bytes, a stat 128 bytes, a dirent 512, attributes 16 MiB, 65 536
      descriptors per team, entry refs 64 MiB; at most 40 symlinks and
      binds per resolution (the C++ loop hangs or overflows its stack).
- [x] No panic on guest input: slices with `get`, checked arithmetic.
- [x] Per-team state goes with the team (tested); a removed team cannot
      get a context back.
- [x] Packages cannot write outside their volume (§22b): entry names
      checked by `hpkg` to be one component; names made from package
      data (`<name>-<version>`, requirements) checked the same and
      skipped otherwise; every file made with `openat2` beneath the
      volume root, `O_EXCL` and `O_NOFOLLOW`, changed through its
      descriptor or with `AT_SYMLINK_NOFOLLOW`; link targets written as
      data and never followed; a link found where a package directory
      goes is replaced, not followed. Tested: a link to an outside
      directory where a package directory goes, a link to an outside
      file where a package file goes, a package name in `packages/`
      linking out of the prefix (all leave the outside untouched).
- [x] Package bounds: at most 2²⁰ entries per package, file data copied
      in 1 MiB pieces, attributes 16 MiB, directory listings 2²⁰
      names, removal depth 1024, `libroot.so` 256 MiB; the reader's own
      bounds (`hpkg`, fuzzed) below. No set-user-id or set-group-id file
      is extracted (the C++ writer lost them through `lchown`).
- [x] `ioctl`: the buffer bounded at 1 MiB (`B_NO_MEMORY`), every offset
      computed with checked arithmetic, each activation name pointer
      checked to lie in the request and end there; a request too short
      for its item count is `B_BAD_VALUE` (the C++ server read past its
      buffer). Unit test with hostile counts and pointers.
- [x] No server memory sent to guests: `get_extended_team_info`'s
      message is zero-padded (the C++ `KMessage` sends uninitialised heap
      bytes in its padding; found by the differential harness).
- [ ] A packagefs `mount` or `CHANGE_ACTIVATION` extracts on a worker:
      a large package set holds that worker for the extraction (6 s for
      the 30 system packages; the C++ server took 306 s). Accepted as
      R2a's worker-slot item; a guest can also fill the disk through
      `packages/`, as it can through any file it writes.
- [ ] `systemfs` mounts any host directory a guest names, as the C++
      server: the mount table is the grant. Decide whether to restrict it
      (P2's mount table).
- [ ] Any team may mount and unmount (parity), and unmount volumes in use.
- [x] Fuzz target for the file-system calls (the ioctl buffer parser
      first): `package_activation`, then `servercalls` over a scratch
      prefix; first 10-minute runs clean.
- [ ] Hostile-client tests for `mount` of `systemfs` over `/` and for many
      teams filling entry refs.

**D items**

- [x] Lock order written before the code (`hyclone-vfs` crate docs,
      `fs_calls`): teams → io (leaf); the VFS's mount table and entry refs
      below everything, never together, never across host or guest I/O.
      The G1 deadlock (VFS lock held while sending a node-monitor message
      that waits on a guest) cannot recur in this form: no VFS lock is held
      across anything that waits, and mount notifications are to be sent
      after `mount` returns.
- [x] No file-system call blocks on another call.
- [x] No lock across an extraction: a packagefs volume has a `busy`
      flag for extraction, activation changes and clean-up; a second one
      is `B_BUSY` (the C++ server held a mutex across the whole
      extraction, and its VFS lock across `mount`'s).
- [ ] Host I/O on a slow or hung file system (a FUSE mount under
      `/SystemRoot`) holds a worker slot, like guest memory I/O (R2a's
      accepted item).
- [ ] Stress test: concurrent renames, mounts, lookups (and, with R2f,
      watches) under the watchdog.
- [ ] Independent audit of `hyclone-vfs` and `fs_calls`.

## R2f: messaging, notifications, node monitoring, debugger

Ported (ARCHITECTURE.md §23): the messaging service, team, thread and
system notifications, node monitoring over inotify, the debugger calls.

**Inventory** (every argument guest-controlled): semaphore ids
(`register_messaging_service`), objects, flags, ports and tokens
(`start_watching_system`, `start_watching`, `stop_*`), devices and nodes,
a debug string and its length, team and port ids
(`install_team_debugger`), nub port, thread and write lock ids
(`register_nub`). Also guest-controlled: **the messaging areas**, which the
registrar maps and may write anything into while the server writes them;
and the host directories a guest has watched (their entries' names come
from the host). What they make the server do: create and map four 16 KiB
files, run one delivery thread per service and one inotify thread, hold
listeners and host watches, send a request to another team, write to a
debugger's port.

**S items**

- [x] Notification queues bounded per listener and in total
      (`hyclone_kernel::Deliveries`: 256 messages a target, 4096 messages
      and 1 MiB in all; a slow listener loses notifications, pushing never
      waits); the messaging areas a fixed pool of four (the C++ server
      creates them without bound). Tested (kernel unit tests, loom).
- [x] The messaging areas are untrusted: every header field and command
      offset checked with checked arithmetic, a bad header counts as a
      full area; the mapping's accessors are bounds-checked atomics.
      Tested: a registrar writing garbage into its area (socket test).
- [x] Listener bounds: 4096 system listeners and 4096 node listeners per
      team (`B_NO_MEMORY`); listeners and host watches go with their team.
- [x] Listeners are their team's: another team cannot stop them (the C++
      server matched by port and token alone).
- [x] Host watches through an `O_PATH` descriptor of the node, never a
      path: a watched symlink cannot make the server watch its target
      (socket test).
- [x] Debugger attach under the system's rules: the debugger port must be
      the caller's, no team debugs itself, another user's team needs the
      guest's root; `register_nub` only hands over the caller's own
      semaphore. Stricter than the C++ server (§23).
- [x] `debug_output` reads at most 4096 bytes (the C++ server allocates
      what the guest names: a length of 2⁴⁰ aborts it).
- [x] Fuzzing: the `servercalls` target reaches every R2f call (seeds
      `messaging`, `nodes`, `debugger`) and checks nothing is left; 10
      minutes clean on 2026-12-19: 587 498 inputs, 9356 edges, no crash,
      leak or hang (fuzz/README.md).
- [ ] The debugger port is still deletable by any team (`delete_port`
      has no permission check, R2a parity).
- [ ] Watches count against the user's `max_user_watches`, shared with
      the desktop; no global cap beyond 4096 per team.

- [x] **A guest could crash the server by shrinking a messaging area's
      file (high; found in the R2f review, fixed 2026-12-19).** The
      server maps the messaging areas, and the file behind each lay in
      `shm/`, where any guest of the user opens it by path; `ftruncate`
      made the server's next access past the new end fault (`SIGBUS`),
      which no bounds check prevents. The C++ server has the same
      exposure. Kernel areas are now sealed memfds (`F_SEAL_SHRINK`,
      `F_SEAL_GROW`, `F_SEAL_SEAL`), and their name in `shm/` is a link to
      the server's descriptor (`/proc/<server>/fd/<n>`): guests open the
      same path as before, and any resize is refused with `EPERM`. Test
      `a_guest_cannot_shrink_a_messaging_area`. A forked registrar's copy
      of a clone of such an area fails (the copy opens names with
      `O_NOFOLLOW`) and leaves the area unshared, as any failed copy.

**D items**

- [x] No notification delivered while a registry lock is held: events are
      collected (`notify::Notices`, in `Orphans`) and delivered when
      dropped, after the locks; delivery only pushes onto the queue.
- [x] Lock order written before the code (`node_monitor`, `messaging`,
      `notify`, `debug` module docs): the node monitor's locks are never
      held across a VFS call, and the inotify thread never takes a VFS
      lock while holding its own (the G1 deadlock cannot recur).
- [x] Only the delivery thread waits for the registrar (its benaphore),
      holding no server lock; a registrar that holds its lock stalls only
      that thread (socket test).
- [x] `install_team_debugger`, the one new blocking call: no lock across
      its waits, its slot given back; tested on a one-slot server with the
      debuggee a second process.
- [x] A debugged team dying while stopped: its main thread blocked on the
      nub port, the process killed; the reaper (every second) removes the
      team, the debugger gets `TEAM_DELETED`, the nub port goes (test
      `the_debugger_attaches_and_hears_its_team_die_while_stopped`). A
      debugger dying frees its teams (unit test).
- [x] Loom models for the new kernel wait object (`Deliveries`): a push
      wakes the delivery thread, a close ends its wait.
- [ ] A thread blocked in a call when its process dies stays blocked until
      that call's object wakes it (the team itself goes at the next reap);
      one server thread per such connection.
- [ ] Stress test with watches (with R2e's) and an independent audit.

## R2g: the switch

**S:** the full security suite, the guest end-to-end tests and the prefix
comparison with `HYCLONE_RUST_SERVER` on; the server binary's imports
checked again (no mount functions, as phase 1 requires).

**D:** a soak run (guest `bash`, the system servers of G1, repeated for
hours) under the call watchdog, with thread dumps on any stall (tooling
6). No switch to the default (R1 → R2) while a stall is open.

**Done 2026-12-19** (ARCHITECTURE.md §24):

- [x] Security suite with the Rust server installed as `hyclone_server`:
      23 of 23, the import check (no mount functions) included.
- [x] Guest `bash`, G1 and the prefix comparison with the option on
      (§24.4).
- [x] Soak (`hyclone-deps/r2g-soak.sh`, in the build image, in a private
      network namespace): the Rust server with `launch_daemon`, the system
      servers and app_server on the remote screen; for 21 minutes a guest
      `bash` (`echo; id -un; ls | wc; roster`) after another, every 20th
      a fork loop and `screenmode`; each guest call under a 60 s watchdog
      that saves the server's and every guest's threads (state, `wchan`,
      system call, kernel stack where readable; `gdb` is not in the build
      image) on a stall. Result: 9 227 iterations, 0 failures, 0 stalls; the
      server's threads 37 → 36, descriptors 86 → 84, RSS 48 988 → 49 372
      kB; app_server alive at the end. Log: 28 220 → 29 186 bytes, 46
      bytes a minute (the one repeat summary a minute; before `Repeats`,
      the same load wrote about 26 KB a minute until the limiter's
      window held it); the guests' `var/log/syslog` 454 → 538 bytes.
- [x] **Logging audit** (the common S item, first applied here): every
      log call of `hyclone-server-core`, `hyclone-server`, `hyclone-vfs`,
      `hyclone-auth` (none) and `hyclone-kernel` (only `log.rs`) listed
      below, with what triggers it and how it is bounded. "Transition":
      logged when a condition appears or clears; "event": logged per
      occurrence, under a limiter when a guest can repeat it; "once":
      start-up or exit.

| Where | What triggers it | Bound |
|---|---|---|
| `debug.rs` debug output | a guest's `debug_output`, per call | `Repeats` (each line once per run, a summary a minute), then `RateLimit` 2048 + 120/min; 1 KiB shown, escaped |
| `dispatch.rs` (2) refused claims | any client's bad `connect`/`request_ack`, per call | `RateLimit` 32 + 10/min; numbers only |
| `server.rs` rejected peer | authentication failure, per connection | `RateLimit` 32 + 10/min (event) |
| `server.rs` places full / no thread | persistent condition, per attempt | `Condition` (transition: appears, clears with the count) |
| `server.rs` listening socket unusable | accept loop | once (the loop ends) |
| `server.rs` no reaper thread | start-up | once |
| `server.rs` shutdown | a guest's `shutdown` | once (the process exits) |
| `team_calls.rs` exec wait ran out | a guest's `exec`, per exec | `RateLimit` 32 + 10/min (event) |
| `fs_calls.rs` unknown activation type | per ioctl item | removed |
| `packages.rs` (23) package messages | start-up, and a guest's packagefs `mount` and activation `ioctl` | `RateLimit` 8192 + 60/min; names 256 bytes shown, escaped; packages left unchanged by an earlier run counted, not listed (no replay) |
| `setup.rs` (6) prefix set-up | start-up | once per start; fixed names |
| `sys.rs` activation socket not usable | start-up | once |
| `main.rs` (16) | start-up, launch_daemon start and end | once per start |
| `log.rs` | the limiters' own lines | as above |

The reaper, the delivery threads and the inotify thread log nothing.

**Syncs** (`sync_all`, `sync_data`, `fsync`, `fdatasync`, `O_SYNC`,
`O_DSYNC`, `syncfs` grepped in `hyclone-server-core`, `hyclone-server`,
`hyclone-vfs`, `hyclone-auth`, `hyclone-kernel`, `hpkgvfs`): none.

**State files**, each written only when its content changes (test:
`hyclone-vfs/tests/users.rs`, a restart with unchanged users leaves the
inode, modification and change times of each of them as they were):

| File | Written |
|---|---|
| `boot/system/etc/passwd`, `group` | on change (compared first) |
| `boot/system/settings/network/{hostname,hosts,resolv.conf}` | on change (compared first; were rewritten at every start) |
| the root links (`bin`, `etc`, `lib`, …) | on change (a link with the right target is kept; were recreated at every start) |
| `boot/system/etc/shadow` | created once if missing (`etc` made, and `boot/system` made writable for it, only if missing; was chmod'ed at every start) |
| packagefs state directories | made if missing; the volume root chmod'ed only if not writable (was at every start) |
| `boot/system/lib/libroot.so` | on change (compared first; was rewritten, about 2.5 MB, at every start and packagefs mount) |
| extracted packages | only what changed (§22b, `hpkgvfs/tests/tree.rs`: a restart rewrites nothing) |
| `boot/system` and the packagefs roots | chmod'ed only when a state directory must be made (were at every start: the change time moved) |
| modes set by extraction | only when different |
| (no log file) | the server logs to its standard error stream only |

Files the server writes into the prefix are replaced, never appended to,
so nothing grows across runs. The guests'
own `var/log/syslog` (syslog_daemon) is the system's, which rotates it
at its own size cap; its growth is in the soak result. The C++ server
logs every debug output line and a line per connection, unbounded; it is
not fixed (it goes at R3).

## R3: the loader

**S:** the loader runs in the guest process and parses ELF images and
the environment: its parsers are fuzzed; it trusts the server only for
what the protocol defines; no `unsafe` without a SAFETY comment checked
by a second reader.

**D:** single-threaded until `exec`, but signal handlers run in it: no
lock taken in a signal handler that the interrupted code may hold.

- [x] **Signal handlers** (2026-12-23, docs/rust/LOADER.md §1.3, §3):
      hostcalls block the guest's signals except at their waits, every
      loader lock is a `SignalMutex` (blocked while held), the loader's
      own handlers are async-signal-safe (`SIGREQUEST` only writes to a
      pipe; `SIGKILLTHR` makes system calls and leaves the guest code).
- [x] **Fork:** every loader lock taken before `fork`, released in both.
- [x] **`unsafe` in one module**, inventoried (LOADER.md §4: 104 sites,
      111 since the R3 rest of 2026-12-23: the profiler's timers and
      registers, `sigaltstack`, minus the connection steal); the core
      crate forbids it and runs under Miri.
- [x] **ELF parser fuzzed** (`fuzz/fuzz_targets/loader_elf.rs`).
- [x] **Independent audit** of the SAFETY comments and of the lock graph
      (review of 493199c, 2026-12-23): its findings fixed or answered
      (LOADER.md §3.1a).
- [x] **A handler's servercall during a servercall** (2026-12-23,
      LOADER.md §3.1b): served on a secondary connection of the thread
      (`connect_secondary`, claimed as `connect`), three levels deep; a
      fourth is refused with `B_WOULD_BLOCK`, reported once. A call after
      a handler's jump out of a wait is told apart by the stack and
      abandons that wait. Guest checks in `tests/guest/programs/loader.c`.
- [x] **The profiler's signal handler** (2026-12-23, LOADER.md §7, 2):
      touches only static slots through atomics and copies the stack with
      `process_vm_readv`; the nub claims a slot only between two samples.
      `write_debugger_area` lets a debugged team write only into the
      sample area its installed debugger named in a
      `B_DEBUG_MESSAGE_START_PROFILER` to the team's nub port (the server
      reads it as the message is written), while that profile is live or
      once after its stop, inside the area, at most 64 KiB a call, with the
      area pinned for the copy (the debugger's `unregister_area`,
      `resize_area` and `unmap_memory` over it wait until it ends; the
      registry itself is not held across the cross-process copy); monika
      unregisters an area before it unmaps it (fix round after the review
      of `6e9b1fc`; the pin since the R3 follow-ups). Known limit: a
      debugger that calls `exec` while a copy is under way is not
      covered: no area call comes before the new image's mappings, so
      the pin cannot hold them back (nor could the registry lock
      before). `process_vm_writev` checks ptrace access again at each
      call, so after a set-user-id `exec` the write is refused; after
      an ordinary `exec` it can land in the new image's memory.
- [ ] **Second reader** of the SAFETY comments added in the R3 rest
      (`sys/profile.rs`, `signals::on_altstack`, the aarch64 assembly of
      `sys/jump.rs`).

## R4: monika

**S:** `no_std`, no allocator: every buffer is the caller's, bounded by
the syscall's own limits; conversions are `hyclone-convert`'s (fuzzed).

- [x] **Logging audit of the C++ monika** (2026-12-21, ANTIPATTERNS.md
      pass 34): all 45 diagnostic sites; every one a guest can reach on
      each call reports once per process (`trace_once`, `ONCE` in
      `linux/linux_debug.h`). The Rust monika keeps the rule: a
      diagnostic on a per-call path is once per call site and process,
      async-signal-safe.

**D:** the hardest class: monika runs inside every guest thread, in
signal handlers, and across `fork`. Rules to enforce and test: no lock
held across a servercall that can block on another guest thread; locks
reset or abandoned in the child after `fork` (a lock held by another
thread at `fork` time never unlocks in the child); only async-signal-safe
paths in handlers. A test forks while other threads hold each monika
lock.

## R5: removal

Each group's removal commit (REMOVAL.md) requires its step's S and D
sections here to be closed, or each open item recorded as accepted with a
reason.
