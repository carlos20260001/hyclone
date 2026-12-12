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
   process.
6. **Thread dumps on guest-test timeouts** (R2g): when an end-to-end test
   times out, `gdb -batch -p <server> -ex "thread apply all bt"` is saved
   with the logs.
7. **Model checking of the kernel objects** (optional): `loom` over
   `Port`, `Semaphore` and `Workers` behind a `cfg(loom)` build, if the
   stress harness ever finds a stall it cannot explain. It is a
   development dependency only.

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
- [ ] Fuzz target for the 20 calls (tooling item 5).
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
- [ ] **A dead client's blocking wait is not cancelled.** Its server thread
      and connection place stay until the wait ends (forever for
      `acquire_sem` with no timeout). Watch the connection's socket or the
      peer's pidfd during blocking waits.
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
- [ ] Fuzz target for the 13 calls (tooling item 5).
- [ ] Differential tests against the C++ server (S4's area tests).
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

**S:** `spawn`/`exec` hand-offs take the new process's identity from its
pidfd, never from the caller's claim (as `fork` does since phase 1);
`send_data`'s buffer is bounded; `kill_thread`/`kill_team` (missing in
the C++ server, SYSCALL-INVENTORY.md) only reach the caller's own teams
under the system's rules; image paths are recorded, never opened, by the
server.

**D:** `wait_for_team`, `wait_for_thread` and `receive_data` block: each
gets a one-slot test, and the waits are woken by team removal (no waiter
left behind by a dead team). PID reuse is handled through pidfds, never
by PID alone.

## R2d: server-to-client requests

**S:** a request is only answered by the thread it was sent to (the
`request_ack` claim check, as `connect`); reply sizes bounded; signals
sent with `pidfd_send_signal` to held processes only.

**D:** the first place the server waits *for a client*. Every such wait
has a timeout, holds no lock, and is cancelled when the client's team
goes. The cycle to rule out: the server waits for client thread A, which
is itself blocked in a servercall that waits for the server's reply. A
test makes exactly that happen.

## R2e: VFS, `hpkgvfs`, `packagefs`

**S:** the largest surface. Path resolution with `openat2` and
`RESOLVE_BENEATH`/`RESOLVE_NO_MAGICLINKS` (no `..` or symlink escape from
the prefix); `hostfs` limited to what the mount table grants (P2); no
check-then-use races on paths (operate on descriptors); package input is
the fuzzed `hpkg` reader; attribute sizes bounded; directory listings
streamed, not collected whole.

**D:** the VFS / node-monitor deadlock found during G1 (fixed in the C++
server) is the model case: the order between the VFS, a mount's lock and
the node monitor is written down before the code, and the inotify thread
never takes a VFS lock while holding its own. Stress test: concurrent
renames, watches and lookups.

## R2f: messaging, notifications, node monitoring, debugger

**S:** notification queues bounded per listener (a slow listener loses
notifications, never stalls the server or grows without bound); inotify
watch counts bounded per team; debugger attach only to the caller's own
teams under the system's rules, and the debugger port protected from
other teams.

**D:** no notification delivered while a registry lock is held (collect,
release, then deliver); the debugger's stop/continue cycle tested for a
debugged team that dies while stopped.

## R2g: the switch

**S:** the full security suite, the guest end-to-end tests and the prefix
comparison with `HYCLONE_RUST_SERVER` on; the server binary's imports
checked again (no mount functions, as phase 1 requires).

**D:** a soak run (guest `bash`, the system servers of G1, repeated for
hours) under the call watchdog, with thread dumps on any stall (tooling
6). No switch to the default (R1 → R2) while a stall is open.

## R3: the loader

**S:** the loader runs in the guest process and parses ELF images and
the environment: its parsers are fuzzed; it trusts the server only for
what the protocol defines; no `unsafe` without a SAFETY comment checked
by a second reader.

**D:** single-threaded until `exec`, but signal handlers run in it: no
lock taken in a signal handler that the interrupted code may hold.

## R4: monika

**S:** `no_std`, no allocator: every buffer is the caller's, bounded by
the syscall's own limits; conversions are `hyclone-convert`'s (fuzzed).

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
