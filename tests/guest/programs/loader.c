/* The Rust loader's guest checks (docs/rust/LOADER.md §6): descriptors
   near the top of the guest's range, fork while another thread holds
   monika's signal lock, two threads waiting for one thread, the
   profiler's samples with remove_team_debugger, a signal handler's
   servercalls while its thread waits in one, per-page protections
   enforced on the pages, within a team and between two that share an
   area, and the team and image info calls at each struct size the
   kernel accepts. Prints "ok"/"FAIL" per check; exits 0 when all pass. */
#include <OS.h>
#include <image.h>
#include <stddef.h>
#include <debugger.h>
#include <errno.h>
#include <setjmp.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/wait.h>
#include <unistd.h>

static int failures;
#define CHECK(what, cond) do { int _c = (cond); printf("%s %s\n", _c ? "ok  " : "FAIL", what); if (!_c) failures++; } while (0)

static void
check_descriptors(void)
{
	int fds[256];
	int count = 0, highest = -1;
	for (; count < 200; count++) {
		fds[count] = open("/dev/null", O_RDONLY);
		if (fds[count] < 0)
			break;
		if (fds[count] > highest)
			highest = fds[count];
	}
	CHECK("200 descriptors open", count == 200 && highest >= 200);
	int closed = 0;
	for (int i = 0; i < count; i++) {
		if (fds[i] >= 64 && close(fds[i]) == 0)
			closed++;
		else if (fds[i] >= 64)
			printf("     close(%d): %s\n", fds[i], strerror(errno));
	}
	int high = 0;
	for (int i = 0; i < count; i++)
		high += fds[i] >= 64;
	CHECK("close of the descriptors at 64 and above", closed == high && high > 0);
	CHECK("dup2 onto 150", dup2(0, 150) == 150);
	CHECK("close of 150", close(150) == 0);
	CHECK("dup2 onto 250", dup2(0, 250) == 250 && close(250) == 0);
	for (int i = 0; i < count; i++) {
		if (fds[i] < 64)
			close(fds[i]);
	}
}

static volatile int sStop;

static void
on_signal(int sig)
{
	(void)sig;
}

static status_t
sigaction_loop(void* data)
{
	(void)data;
	struct sigaction action;
	memset(&action, 0, sizeof(action));
	action.sa_handler = on_signal;
	while (!sStop)
		sigaction(SIGUSR1, &action, NULL);
	return 0;
}

static void
check_fork_under_signal_lock(void)
{
	fflush(stdout);
	thread_id busy = spawn_thread(sigaction_loop, "sigaction loop", B_NORMAL_PRIORITY, NULL);
	resume_thread(busy);
	int ok = 0, rounds = 100;
	for (int i = 0; i < rounds; i++) {
		pid_t child = fork();
		if (child == 0) {
			struct sigaction action;
			memset(&action, 0, sizeof(action));
			action.sa_handler = on_signal;
			sigaction(SIGUSR2, &action, NULL);
			_exit(0);
		}
		if (child < 0)
			break;
		int status = -1;
		for (int t = 0; t < 500; t++) {
			if (waitpid(child, &status, WNOHANG) == child)
				break;
			snooze(10000);
		}
		if (status == 0)
			ok++;
		else {
			printf("     child %d of %d (pid %d): status %#x\n", i, rounds, (int)child, status);
			kill(child, SIGKILL);
			waitpid(child, NULL, 0);
		}
	}
	sStop = 1;
	status_t value;
	wait_for_thread(busy, &value);
	CHECK("fork while another thread takes the signal lock (100 children)", ok == rounds);
}

static thread_id sTarget;

static status_t
sleeper(void* data)
{
	(void)data;
	snooze(200000);
	return 7;
}

static status_t
waiter(void* data)
{
	status_t value = -1;
	status_t error = wait_for_thread(sTarget, &value);
	*(status_t*)data = error == B_OK ? value : error;
	return 0;
}

static void
check_two_waiters(void)
{
	status_t results[2] = { -1, -1 };
	sTarget = spawn_thread(sleeper, "sleeper", B_NORMAL_PRIORITY, NULL);
	thread_id a = spawn_thread(waiter, "waiter a", B_NORMAL_PRIORITY, &results[0]);
	thread_id b = spawn_thread(waiter, "waiter b", B_NORMAL_PRIORITY, &results[1]);
	resume_thread(a);
	resume_thread(b);
	snooze(50000);
	resume_thread(sTarget);
	status_t ignored;
	wait_for_thread(a, &ignored);
	wait_for_thread(b, &ignored);
	CHECK("two threads waiting for one get its value", results[0] == 7 && results[1] == 7);
}

static status_t
spin(void* data)
{
	(void)data;
	volatile unsigned counter = 0;
	for (;;)
		counter++;
	return 0;
}

/* A debugger profiles a spinning thread of a child team
   (debug/user_debugger.cpp: B_DEBUG_MESSAGE_START_PROFILER, the sampling
   timer, B_DEBUG_MESSAGE_STOP_PROFILER), then removes itself
   (_user_remove_team_debugger). */
static void
check_profiler(void)
{
	fflush(stdout);
	pid_t child = fork();
	if (child == 0) {
		thread_id t = spawn_thread(spin, "spin", B_NORMAL_PRIORITY, NULL);
		resume_thread(t);
		for (;;)
			snooze(1000000);
	}
	thread_id spinner = -1;
	for (int t = 0; t < 200 && spinner < 0; t++) {
		snooze(10000);
		int32 cookie = 0;
		thread_info info;
		while (get_next_thread_info(child, &cookie, &info) == B_OK) {
			if (info.thread != child)
				spinner = info.thread;
		}
	}
	port_id debuggerPort = create_port(100, "loader_checks debugger");
	port_id replyPort = create_port(10, "loader_checks reply");
	port_id nub = install_team_debugger(child, debuggerPort);
	void* address = NULL;
	area_id area = create_area("loader_checks samples", &address, B_ANY_ADDRESS,
		64 * 1024, B_NO_LOCK, B_READ_AREA | B_WRITE_AREA);
	CHECK("profiler: a debugger and a sample area", spinner >= 0 && nub >= 0 && area >= 0);

	debug_nub_start_profiler start;
	memset(&start, 0, sizeof(start));
	start.reply_port = replyPort;
	start.thread = spinner;
	start.interval = 1000;
	start.sample_area = area;
	start.stack_depth = 1;
	write_port(nub, B_DEBUG_MESSAGE_START_PROFILER, &start, sizeof(start));
	debug_nub_start_profiler_reply started;
	memset(&started, 0, sizeof(started));
	int32 code;
	ssize_t size = read_port_etc(replyPort, &code, &started, sizeof(started),
		B_RELATIVE_TIMEOUT, 2000000);
	CHECK("profiler: started", size >= 0 && started.error == B_OK);

	snooze(300000);
	debug_nub_stop_profiler stop;
	memset(&stop, 0, sizeof(stop));
	stop.reply_port = replyPort;
	stop.thread = spinner;
	write_port(nub, B_DEBUG_MESSAGE_STOP_PROFILER, &stop, sizeof(stop));
	debug_profiler_update update;
	memset(&update, 0, sizeof(update));
	size = read_port_etc(replyPort, &code, &update, sizeof(update),
		B_RELATIVE_TIMEOUT, 2000000);
	int nonzero = 0;
	const addr_t* samples = (const addr_t*)address;
	for (int i = 0; i < update.sample_count && i < 64 * 1024 / (int)sizeof(addr_t); i++)
		nonzero += samples[i] != 0;
	printf("     %d samples, %d dropped\n", (int)update.sample_count,
		(int)update.dropped_ticks);
	CHECK("profiler: samples in the debugger's area",
		size >= 0 && update.stopped && update.sample_count > 0
			&& nonzero == update.sample_count);

	CHECK("remove_team_debugger", remove_team_debugger(child) == B_OK);
	CHECK("remove_team_debugger again: B_BAD_VALUE",
		remove_team_debugger(child) == B_BAD_VALUE);
	port_id again = install_team_debugger(child, debuggerPort);
	CHECK("a debugger again after the removal", again >= 0);
	if (again >= 0)
		remove_team_debugger(child);

	kill(child, SIGKILL);
	waitpid(child, NULL, 0);
	delete_area(area);
	delete_port(replyPort);
	delete_port(debuggerPort);
}

static port_id sWaitPort;
static port_id sHandlerPort;
static volatile int sHandlerCalls;
static volatile status_t sHandlerResult;
static sigjmp_buf sJump;

/* A servercall in a handler that interrupted a wait in one. */
static void
on_usr1_call(int sig)
{
	(void)sig;
	sHandlerResult = write_port(sHandlerPort, 42, "x", 1);
	sHandlerCalls++;
}

static void
on_usr1_jump(int sig)
{
	(void)sig;
	sHandlerCalls++;
	siglongjmp(sJump, 1);
}

/* Signals `target` once it waits, then writes the message it waits for. */
static status_t
poker(void* data)
{
	thread_id target = *(thread_id*)data;
	snooze(150000);
	send_signal(target, SIGUSR1);
	snooze(150000);
	write_port(sWaitPort, 7, "y", 1);
	return 0;
}

/* docs/rust/LOADER.md §1.3, rule 4: the handler's call is served on a
   secondary connection; the wait under it restarts with SA_RESTART
   (signal.cpp:handle_signals) or ends with B_INTERRUPTED. */
static void
check_handler_servercall(int flags, const char* what)
{
	sWaitPort = create_port(4, "loader_checks wait");
	sHandlerPort = create_port(4, "loader_checks handler");
	sHandlerCalls = 0;
	sHandlerResult = B_ERROR;
	struct sigaction action;
	memset(&action, 0, sizeof(action));
	action.sa_handler = on_usr1_call;
	action.sa_flags = flags;
	sigaction(SIGUSR1, &action, NULL);
	thread_id self = find_thread(NULL);
	thread_id helper = spawn_thread(poker, "poker", B_NORMAL_PRIORITY, &self);
	resume_thread(helper);
	int32 code = 0;
	char buf[4];
	ssize_t got = read_port_etc(sWaitPort, &code, buf, sizeof(buf), B_RELATIVE_TIMEOUT, 5000000);
	int32 handlerCode = 0;
	ssize_t handlerGot = read_port_etc(sHandlerPort, &handlerCode, buf, sizeof(buf),
		B_RELATIVE_TIMEOUT, 0);
	status_t ignored;
	wait_for_thread(helper, &ignored);
	char line[160];
	snprintf(line, sizeof(line), "a handler's servercall during a wait in one, %s", what);
	int waitOk = (flags & SA_RESTART) ? (got == 1 && code == 7) : got == B_INTERRUPTED;
	if (!waitOk || sHandlerCalls != 1 || sHandlerResult != B_OK || handlerGot != 1)
		printf("     wait %ld code %d; handler %d calls, %s, read %ld\n", (long)got,
			(int)code, sHandlerCalls, strerror(sHandlerResult), (long)handlerGot);
	CHECK(line, waitOk && sHandlerCalls == 1 && sHandlerResult == B_OK
		&& handlerGot == 1 && handlerCode == 42);
	action.sa_handler = SIG_DFL;
	sigaction(SIGUSR1, &action, NULL);
	delete_port(sWaitPort);
	delete_port(sHandlerPort);
}

static sem_id sSem;

/* Signals `target` while it waits, then releases sSem once. */
static status_t
releaser(void* data)
{
	thread_id target = *(thread_id*)data;
	snooze(150000);
	send_signal(target, SIGUSR1);
	snooze(150000);
	release_sem(sSem);
	return 0;
}

static status_t
deeper_acquire(int depth)
{
	volatile char pad[256];
	pad[0] = (char)depth;
	if (depth > 0)
		return deeper_acquire(depth - 1) + pad[0] - (char)depth;
	return acquire_sem_etc(sSem, 1, B_RELATIVE_TIMEOUT, 3000000);
}

/* A handler jumps out of a wait in acquire_sem; the thread then waits for
   the semaphore again from a deeper frame. The release that comes after
   must reach that wait: the first one ended when the handler started
   (signal.cpp:handle_signals), so it cannot take the count. */
static void
check_jump_then_deeper_call(void)
{
	sSem = create_sem(0, "loader_checks jump");
	struct sigaction action;
	memset(&action, 0, sizeof(action));
	action.sa_handler = on_usr1_jump;
	sigaction(SIGUSR1, &action, NULL);
	thread_id self = find_thread(NULL);
	thread_id helper = spawn_thread(releaser, "releaser", B_NORMAL_PRIORITY, &self);
	resume_thread(helper);
	volatile int jumped = 0;
	if (sigsetjmp(sJump, 1) == 0)
		acquire_sem(sSem);
	else
		jumped = 1;
	status_t acquired = deeper_acquire(50);
	status_t ignored;
	wait_for_thread(helper, &ignored);
	if (!jumped || acquired != B_OK)
		printf("     jumped %d, acquire: %s\n", jumped, strerror(acquired));
	CHECK("a release after a handler jumped out of acquire_sem reaches the next wait",
		jumped && acquired == B_OK);
	action.sa_handler = SIG_DFL;
	sigaction(SIGUSR1, &action, NULL);
	delete_sem(sSem);
}

/* The handler of check_handler_servercall on an alternate signal stack. */
static void
check_handler_servercall_on_altstack(void)
{
	stack_t stack;
	memset(&stack, 0, sizeof(stack));
	stack.ss_size = 64 * 1024;
	stack.ss_sp = malloc(stack.ss_size);
	int set = stack.ss_sp != NULL ? sigaltstack(&stack, NULL) : -1;
	if (set != 0)
		printf("     sigaltstack: %d, %s\n", set, strerror(errno));
	CHECK("an alternate signal stack", set == 0);
	check_handler_servercall(SA_RESTART | SA_ONSTACK, "SA_RESTART, on the alternate stack");
	stack.ss_flags = SS_DISABLE;
	sigaltstack(&stack, NULL);
	free(stack.ss_sp);
}

static volatile int sRealtimeCaught;

static void
on_realtime(int sig, siginfo_t* info, void* context)
{
	(void)context;
	sRealtimeCaught = (info != NULL && info->si_signo == sig) ? sig : -sig;
}

/* A realtime signal is sent, held blocked, read back in the mask and in
   the pending set, then caught under its own number. */
static void
check_realtime_signal(void)
{
	int sig = SIGRTMIN + 1;
	struct sigaction action;
	memset(&action, 0, sizeof(action));
	action.sa_sigaction = on_realtime;
	action.sa_flags = SA_SIGINFO;
	int installed = sigaction(sig, &action, NULL) == 0;
	sigset_t block, mask, pending;
	sigemptyset(&block);
	sigaddset(&block, sig);
	sigprocmask(SIG_BLOCK, &block, NULL);
	sigprocmask(SIG_BLOCK, NULL, &mask);
	int masked = sigismember(&mask, sig) == 1 && sigismember(&mask, SIGUSR1) == 0;
	sRealtimeCaught = 0;
	raise(sig);
	sigpending(&pending);
	int held = sRealtimeCaught == 0 && sigismember(&pending, sig) == 1
		&& sigismember(&pending, SIGUSR1) == 0;
	sigprocmask(SIG_UNBLOCK, &block, NULL);
	int caught = sRealtimeCaught;
	if (!installed || !masked || !held || caught != sig)
		printf("     SIGRTMIN+1 = %d: installed %d, masked %d, held %d, caught %d\n",
			sig, installed, masked, held, caught);
	CHECK("a realtime signal: blocked, pending, caught under its own number",
		installed && masked && held && caught == sig);
	action.sa_handler = SIG_DFL;
	action.sa_flags = 0;
	sigaction(sig, &action, NULL);
}

/* A handler that jumps out of the wait: the thread's later calls work. */
static void
check_jump_out_of_wait(void)
{
	sWaitPort = create_port(4, "loader_checks wait");
	sHandlerPort = create_port(4, "loader_checks handler");
	sHandlerCalls = 0;
	struct sigaction action;
	memset(&action, 0, sizeof(action));
	action.sa_handler = on_usr1_jump;
	sigaction(SIGUSR1, &action, NULL);
	thread_id self = find_thread(NULL);
	thread_id helper = spawn_thread(poker, "poker", B_NORMAL_PRIORITY, &self);
	resume_thread(helper);
	int32 code = 0;
	char buf[4];
	volatile int jumped = 0;
	if (sigsetjmp(sJump, 1) == 0)
		read_port_etc(sWaitPort, &code, buf, sizeof(buf), B_RELATIVE_TIMEOUT, 5000000);
	else
		jumped = 1;
	status_t written = write_port(sHandlerPort, 5, "z", 1);
	ssize_t got = read_port_etc(sHandlerPort, &code, buf, sizeof(buf), B_RELATIVE_TIMEOUT, 1000000);
	status_t ignored;
	wait_for_thread(helper, &ignored);
	/* The message the helper wrote after the jump is still queued. */
	int32 later = 0;
	ssize_t queued = read_port_etc(sWaitPort, &later, buf, sizeof(buf), B_RELATIVE_TIMEOUT, 1000000);
	CHECK("calls after a handler jumped out of a wait",
		jumped && written == B_OK && got == 1 && code == 5 && queued == 1 && later == 7);
	action.sa_handler = SIG_DFL;
	sigaction(SIGUSR1, &action, NULL);
	delete_port(sWaitPort);
	delete_port(sHandlerPort);
}

/* set_area_protection_test1's child (vm/vm.cpp:vm_clone_area): a forked
 * child's clone of its parent's area that is not B_CLONEABLE_AREA fails
 * with B_NOT_ALLOWED, and its exit(1) after that ends it cleanly: the
 * parent's wait_for_thread gets status 1, and the parent goes on. */
static void
check_child_exit_after_refused_clone(void)
{
	int* address;
	area_id area = create_area("loader_checks private", (void**)&address,
		B_ANY_ADDRESS, B_PAGE_SIZE, B_NO_LOCK, B_READ_AREA);
	fflush(stdout);
	pid_t child = fork();
	if (child == 0) {
		int* clone;
		area_id cloned = clone_area("child clone", (void**)&clone,
			B_ANY_ADDRESS, B_READ_AREA, area);
		exit(cloned == B_NOT_ALLOWED ? 1 : 2);
	}
	status_t status = -1;
	status_t waited = child > 0 ? wait_for_thread(child, &status) : B_ERROR;
	CHECK("a forked child's refused clone of a private area, then exit(1)",
		area >= 0 && waited == B_OK && status == 1);
	delete_area(area);
}

/* set_area_protection_test1's steps on its data areas only (areas 0-2,
 * not the text area whose loss of B_EXECUTE_AREA makes the system's test
 * fault): read-only areas, a writable clone of one in the parent, a fork,
 * the child's refused clone of a parent's area and exit(1), then the
 * parent's set_area_protection(B_READ_AREA | B_WRITE_AREA) and a store into
 * each area, which must succeed (vm/vm.cpp:vm_set_area_protection; the
 * cloned area's cache gets a copy, vm_copy_on_write_area). The parent then
 * reaps the child (status 1) and goes on: no fault anywhere. */
static void
check_set_area_protection_on_data_areas(void)
{
	enum { kCount = 3 };
	area_id areas[kCount];
	int* addresses[kCount];
	int created = 1;
	for (int i = 0; i < kCount; i++) {
		areas[i] = create_area("loader_checks protection", (void**)&addresses[i],
			B_ANY_ADDRESS, B_PAGE_SIZE, B_NO_LOCK, B_READ_AREA);
		created &= areas[i] >= 0;
	}
	int* cloneAddress;
	area_id clone = clone_area("loader_checks protection clone", (void**)&cloneAddress,
		B_ANY_ADDRESS, B_READ_AREA | B_WRITE_AREA, areas[2]);
	fflush(stdout);
	pid_t child = fork();
	if (child == 0) {
		int* address;
		delete_area(area_for(addresses[1]));
		area_id cloned = clone_area("child clone", (void**)&address,
			B_ANY_ADDRESS, B_READ_AREA, areas[1]);
		exit(cloned == B_NOT_ALLOWED ? 1 : 2);
	}
	snooze(200000);
	int set = 1;
	for (int i = 0; i < kCount; i++) {
		set &= set_area_protection(areas[i], B_READ_AREA | B_WRITE_AREA) == B_OK;
		*addresses[i] = child;
	}
	status_t status = -1;
	status_t waited = child > 0 ? wait_for_thread(child, &status) : B_ERROR;
	CHECK("set_area_protection on the data areas, a store into each, the child's exit(1)",
		created && clone >= 0 && set && *addresses[0] == child && *addresses[2] == child
			&& waited == B_OK && status == 1);
	delete_area(clone);
	for (int i = 0; i < kCount; i++)
		delete_area(areas[i]);
}

/* Polls `ready` until it holds: an exact condition another thread sets,
   read every millisecond (no deadline: the runner's timeout ends a hang). */
#define WAIT_UNTIL(ready) do { while (!(ready)) snooze(1000); } while (0)

/* Per-page protections (vm/vm.cpp:_user_set_memory_protection keeps the
 * area whole and gives the pages their own, allocate_area_page_protections)
 * are enforced on the pages themselves. */
static sigjmp_buf sFaultJump;
static volatile sig_atomic_t sFaulted;

static void
on_fault(int sig)
{
	(void)sig;
	sFaulted = 1;
	siglongjmp(sFaultJump, 1);
}

/* Whether storing `value` at `at` faults (SIGSEGV), the store undone. */
static int
store_faults(volatile uint8* at, uint8 value)
{
	struct sigaction action, old;
	memset(&action, 0, sizeof(action));
	action.sa_handler = on_fault;
	sigaction(SIGSEGV, &action, &old);
	sFaulted = 0;
	if (sigsetjmp(sFaultJump, 1) == 0)
		*at = value;
	sigaction(SIGSEGV, &old, NULL);
	return sFaulted;
}

/* Whether calling the code at `at` faults. */
static int
call_faults(void* at)
{
	struct sigaction action, old;
	memset(&action, 0, sizeof(action));
	action.sa_handler = on_fault;
	sigaction(SIGSEGV, &action, &old);
	sFaulted = 0;
	if (sigsetjmp(sFaultJump, 1) == 0)
		((void (*)(void))at)();
	sigaction(SIGSEGV, &old, NULL);
	return sFaulted;
}

static void
check_page_protections(void)
{
	uint8* pages;
	area_id area = create_area("loader_checks pages", (void**)&pages, B_ANY_ADDRESS,
		3 * B_PAGE_SIZE, B_NO_LOCK, B_READ_AREA | B_WRITE_AREA);
	int set = area >= 0 && mprotect(pages + B_PAGE_SIZE, B_PAGE_SIZE, PROT_READ) == 0;
	area_info info;
	int described = get_area_info(area, &info) == B_OK;
	CHECK("a page made read-only: the area stays whole, without access bits of its own",
		set && described && info.size == 3 * B_PAGE_SIZE && info.protection == 0
			&& area_for(pages + 2 * B_PAGE_SIZE) == area);
	CHECK("a store into the read-only page faults",
		set && store_faults(pages + B_PAGE_SIZE, 1));
	CHECK("stores into the pages around it do not",
		set && !store_faults(pages, 2) && !store_faults(pages + 2 * B_PAGE_SIZE, 3)
			&& pages[0] == 2 && pages[2 * B_PAGE_SIZE] == 3 && pages[B_PAGE_SIZE] == 0);
	/* set_area_protection with a bit it does not take is refused before
	 * any page changes (vm/vm.cpp:_user_set_area_protection). */
	status_t refused = set_area_protection(area, B_READ_AREA | B_WRITE_AREA | 0x10);
	CHECK("set_area_protection with a kernel bit: B_BAD_VALUE, the page still read-only",
		refused == B_BAD_VALUE && store_faults(pages + B_PAGE_SIZE, 4));

	/* A fork's copy keeps the per-page protections (vm/vm.cpp:
	 * vm_copy_area), also for an area the loader maps again from its file
	 * after the fork. */
	uint8* shared;
	area_id cloneable = create_area("loader_checks cloneable pages", (void**)&shared,
		B_ANY_ADDRESS, 2 * B_PAGE_SIZE, B_NO_LOCK, B_READ_AREA | B_WRITE_AREA | B_CLONEABLE_AREA);
	int sharedSet = cloneable >= 0
		&& mprotect(shared + B_PAGE_SIZE, B_PAGE_SIZE, PROT_READ) == 0;
	if (sharedSet)
		shared[0] = 'p';
	fflush(stdout);
	pid_t child = fork();
	if (child == 0) {
		int status = 0;
		if (!store_faults(pages + B_PAGE_SIZE, 5) || store_faults(pages, 6))
			status |= 1;
		if (!store_faults(shared + B_PAGE_SIZE, 5) || store_faults(shared, 6))
			status |= 2;
		/* Another team's area that is not writable as a whole gives no
		 * writable clone (vm/vm.cpp:vm_clone_area); a read-only one, whose
		 * pages cannot be written. */
		uint8* clone;
		area_id writable = clone_area("child clone", (void**)&clone, B_ANY_ADDRESS,
			B_READ_AREA | B_WRITE_AREA, cloneable);
		if (writable != B_NOT_ALLOWED)
			status |= 4;
		area_id readable = clone_area("child clone", (void**)&clone, B_ANY_ADDRESS,
			B_READ_AREA, cloneable);
		if (readable < 0 || !store_faults(clone, 7) || clone[0] != 'p')
			status |= 8;
		exit(status);
	}
	status_t status = -1;
	status_t waited = child > 0 ? wait_for_thread(child, &status) : B_ERROR;
	CHECK("a forked child's copies keep the pages' protections",
		set && sharedSet && waited == B_OK && (status & 3) == 0);
	CHECK("another team's clone of an area with per-page protections: not writable",
		sharedSet && waited == B_OK && (status & 12) == 0);
	if (waited == B_OK && status != 0)
		printf("     child status %d\n", (int)status);
	delete_area(cloneable);
	delete_area(area);
}

/* Each team sees the protections of its own mapping of a shared area: a
 * clone's pages made read-only in one team stay writable in the other,
 * and both see each other's stores (vm/vm.cpp:vm_clone_area gives the
 * clone its own protection; set_memory_protection changes the caller's
 * area only). */
static void
check_shared_area_protections(void)
{
	volatile uint8* source;
	area_id area = create_area("loader_checks shared pages", (void**)&source, B_ANY_ADDRESS,
		2 * B_PAGE_SIZE, B_NO_LOCK, B_READ_AREA | B_WRITE_AREA | B_CLONEABLE_AREA);
	fflush(stdout);
	pid_t child = fork();
	if (child == 0) {
		int status = 0;
		volatile uint8* clone;
		area_id cloned = clone_area("child clone", (void**)&clone, B_ANY_ADDRESS,
			B_READ_AREA | B_WRITE_AREA, area);
		if (cloned < 0)
			exit(64);
		if (mprotect((void*)clone, B_PAGE_SIZE, PROT_READ) != 0)
			status |= 1;
		if (!store_faults(clone, 1))
			status |= 2;
		if (store_faults(clone + B_PAGE_SIZE + 1, 0x55))
			status |= 4;
		/* Ready: the parent stores into its first page, which this team
		 * sees through its read-only page. */
		clone[B_PAGE_SIZE] = 1;
		WAIT_UNTIL(clone[0] == 0x77);
		exit(status);
	}
	WAIT_UNTIL(source[B_PAGE_SIZE] == 1);
	int writable = !store_faults(source, 0x77);
	status_t status = -1;
	status_t waited = child > 0 ? wait_for_thread(child, &status) : B_ERROR;
	area_info info;
	CHECK("a page another team made read-only in its clone stays writable here",
		area >= 0 && writable && source[B_PAGE_SIZE + 1] == 0x55
			&& get_area_info(area, &info) == B_OK && (info.protection & B_WRITE_AREA));
	CHECK("the clone's own page is read-only in its team, and sees the stores",
		waited == B_OK && status == 0);
	if (waited == B_OK && status != 0)
		printf("     child status %d\n", (int)status);
	delete_area(area);
}

/* A page without execute access does not run: code copied into two pages
 * of an executable area, the second's execute access taken away. */
static void
check_page_execute(void)
{
#if defined(__x86_64__)
	static const uint8 kReturn[] = { 0xc3 };
#elif defined(__aarch64__)
	static const uint8 kReturn[] = { 0xc0, 0x03, 0x5f, 0xd6 };
#else
	printf("skip page execute: no return instruction for this architecture\n");
	return;
#endif
	uint8* code;
	area_id area = create_area("loader_checks code", (void**)&code, B_ANY_ADDRESS,
		2 * B_PAGE_SIZE, B_NO_LOCK, B_READ_AREA | B_WRITE_AREA | B_EXECUTE_AREA);
	if (area < 0) {
		CHECK("an executable area", 0);
		return;
	}
	memcpy(code, kReturn, sizeof(kReturn));
	memcpy(code + B_PAGE_SIZE, kReturn, sizeof(kReturn));
	__builtin___clear_cache((char*)code, (char*)code + 2 * B_PAGE_SIZE);
	int set = mprotect(code + B_PAGE_SIZE, B_PAGE_SIZE, PROT_READ | PROT_WRITE) == 0;
	CHECK("code runs in the executable page", !call_faults(code));
	CHECK("a call into the page without execute access faults",
		set && call_faults(code + B_PAGE_SIZE));
	delete_area(area);
}

/* Whether `thread` sleeps in the host (its state from /proc). */
static int
asleep(thread_id thread)
{
	thread_info info;
	return get_thread_info(thread, &info) == B_OK && info.state == B_THREAD_ASLEEP;
}

/* Whether a thread waits on `sem` (its count is below 0). */
static int
sem_waited_on(sem_id sem)
{
	int32 count = 0;
	return get_sem_count(sem, &count) == B_OK && count < 0;
}

static volatile int sInCall;
static volatile int sRestarts;
static volatile bigtime_t sLastRestart;
static volatile int sTicking;
static sem_id sTickSem;
static thread_id sTickTarget;

/* A handler that interrupted the call under test: it restarts it. */
static void
on_usr1_restart(int sig)
{
	(void)sig;
	if (sInCall) {
		sRestarts++;
		sLastRestart = system_time();
	}
}

/* Signals sTickTarget every 100 ms, each time once it is seen waiting
   (on sTickSem when that is a semaphore, else asleep with sInCall set),
   for at most 3 s. */
static status_t
ticker(void* data)
{
	(void)data;
	bigtime_t end = system_time() + 3000000;
	while (sTicking && system_time() < end) {
		if (sTickSem >= 0)
			WAIT_UNTIL(!sTicking || sem_waited_on(sTickSem));
		else
			WAIT_UNTIL(!sTicking || (sInCall && asleep(sTickTarget)));
		if (!sTicking)
			break;
		send_signal(sTickTarget, SIGUSR1);
		snooze(100000);
	}
	return 0;
}

/* Runs `wait` (which returns its status) under SA_RESTART handlers every
   100 ms. The kernel keeps the deadline of a relative timeout across
   restarts (syscall_restart.h:syscall_restart_handle_timeout_pre), so the
   call ends 1 s after it started, and less than 1 s after the last
   restart: a restart with the whole timeout again would end 1 s after
   that restart or later. */
static void
check_restart(const char* what, sem_id sem, status_t (*wait)(void*), void* data)
{
	struct sigaction action;
	memset(&action, 0, sizeof(action));
	action.sa_handler = on_usr1_restart;
	action.sa_flags = SA_RESTART;
	sigaction(SIGUSR1, &action, NULL);
	sRestarts = 0;
	sLastRestart = 0;
	sTicking = 1;
	sTickSem = sem;
	sTickTarget = find_thread(NULL);
	thread_id helper = spawn_thread(ticker, "ticker", B_NORMAL_PRIORITY, NULL);
	resume_thread(helper);
	bigtime_t start = system_time();
	sInCall = 1;
	status_t result = wait(data);
	sInCall = 0;
	bigtime_t end = system_time();
	sTicking = 0;
	status_t ignored;
	wait_for_thread(helper, &ignored);
	int restarts = sRestarts;
	bigtime_t sinceRestart = end - sLastRestart;
	int ok = result == B_TIMED_OUT && end - start >= 1000000 && restarts >= 1
		&& sinceRestart < 1000000;
	if (!ok)
		printf("     %s after %lld us, %d restarts, the last %lld us before the end\n",
			strerror(result), (long long)(end - start), restarts, (long long)sinceRestart);
	char line[160];
	snprintf(line, sizeof(line), "a restarted %s keeps what is left of its relative timeout", what);
	CHECK(line, ok);
	action.sa_handler = SIG_DFL;
	action.sa_flags = 0;
	sigaction(SIGUSR1, &action, NULL);
}

static status_t
acquire_for_a_second(void* data)
{
	return acquire_sem_etc(*(sem_id*)data, 1, B_RELATIVE_TIMEOUT, 1000000);
}

static status_t
wait_for_team_for_a_second(void* data)
{
	status_t value;
	return wait_for_thread_etc(*(thread_id*)data, B_RELATIVE_TIMEOUT, 1000000, &value);
}

static void
check_restart_keeps_timeout(void)
{
	sem_id sem = create_sem(0, "loader_checks timeout");
	check_restart("acquire_sem_etc", sem, acquire_for_a_second, &sem);
	delete_sem(sem);

	/* wait_for_thread_etc on a child team's main thread (a pidfd wait in
	   the loader), the child ending after 5 s. */
	fflush(stdout);
	pid_t child = fork();
	if (child == 0) {
		snooze(5000000);
		_exit(0);
	}
	thread_id team = child;
	check_restart("wait_for_thread_etc of a team", -1, wait_for_team_for_a_second, &team);
	kill(child, SIGKILL);
	waitpid(child, NULL, 0);
}

/* Signals `target` once it waits on sSem. */
static status_t
alt_poker(void* data)
{
	thread_id target = *(thread_id*)data;
	WAIT_UNTIL(sem_waited_on(sSem));
	send_signal(target, SIGUSR1);
	return 0;
}

static sigjmp_buf sAltJump;

static void
on_usr1_alt_jump(int sig)
{
	(void)sig;
	siglongjmp(sAltJump, 1);
}

/* Ten times, a handler on the alternate signal stack jumps out of a wait
   in acquire_sem; then the thread's servercalls still work. Linux delivers
   every signal on the alternate stack while the thread is on it, so a call
   on the thread's own stack shows those handlers are gone. */
static void
check_altstack_jumps(void)
{
	stack_t stack;
	memset(&stack, 0, sizeof(stack));
	stack.ss_size = 64 * 1024;
	stack.ss_sp = malloc(stack.ss_size);
	int set = stack.ss_sp != NULL ? sigaltstack(&stack, NULL) : -1;
	sSem = create_sem(0, "loader_checks altstack");
	struct sigaction action;
	memset(&action, 0, sizeof(action));
	action.sa_handler = on_usr1_alt_jump;
	action.sa_flags = SA_ONSTACK;
	sigaction(SIGUSR1, &action, NULL);
	thread_id self = find_thread(NULL);
	volatile int jumped = 0;
	volatile status_t waited = B_OK;
	for (volatile int round = 0; round < 10; round++) {
		volatile thread_id helper = -1;
		/* The jump buffer is set before the helper that signals exists. */
		if (sigsetjmp(sAltJump, 1) == 0) {
			helper = spawn_thread(alt_poker, "alt poker", B_NORMAL_PRIORITY, &self);
			status_t resumed = helper >= 0 ? resume_thread(helper) : helper;
			if (resumed != B_OK) {
				/* The thread's servercalls fail: no helper to wait for. */
				waited = resumed;
				break;
			}
			waited = acquire_sem_etc(sSem, 1, B_RELATIVE_TIMEOUT, 5000000);
		} else
			jumped++;
		status_t ignored;
		wait_for_thread(helper, &ignored);
	}
	action.sa_handler = SIG_DFL;
	action.sa_flags = 0;
	sigaction(SIGUSR1, &action, NULL);
	port_id port = create_port(4, "loader_checks after altstack");
	status_t written = port >= 0 ? write_port(port, 3, "a", 1) : port;
	int32 code = 0;
	char buf[4];
	ssize_t got = port >= 0
		? read_port_etc(port, &code, buf, sizeof(buf), B_RELATIVE_TIMEOUT, 1000000) : port;
	int ok = set == 0 && jumped == 10 && port >= 0 && written == B_OK && got == 1 && code == 3;
	if (!ok)
		printf("     sigaltstack %d, %d jumps (last wait: %s); create_port %d, write %s, read %ld\n",
			set, jumped, strerror(waited), (int)port, strerror(written), (long)got);
	CHECK("servercalls after ten jumps out of waits from alternate-stack handlers", ok);
	if (port >= 0)
		delete_port(port);
	delete_sem(sSem);
	stack.ss_flags = SS_DISABLE;
	sigaltstack(&stack, NULL);
	free(stack.ss_sp);
}

static char sReceived[8];
static volatile int sReceiverJumped;
static volatile int sReceiverReady;
static sigjmp_buf sReceiverJump;
static port_id sReport;

static void
on_usr2_receiver_jump(int sig)
{
	(void)sig;
	siglongjmp(sReceiverJump, 1);
}

/* Waits in receive_data; reports whether a handler jumped and what it got. */
static status_t
receiver(void* data)
{
	(void)data;
	thread_id sender = -1;
	if (sigsetjmp(sReceiverJump, 1) == 0) {
		sReceiverReady = 1;
		receive_data(&sender, sReceived, sizeof(sReceived));
	} else
		sReceiverJumped = 1;
	write_port(sReport, sReceiverJumped, sReceived, sizeof(sReceived));
	return 0;
}

/* A signal during an uninterruptible wait (receive_data:
   B_KILL_CAN_INTERRUPT, thread.cpp:_user_receive_data) does not end it
   (thread.h:thread_is_interrupted); signal.cpp:handle_signals runs the
   handler once the call returns. A handler that jumps out then finds the
   message received; none runs before the message comes. The signal comes
   once the receiver is past its sigsetjmp and asleep, in receive_data. */
static void
check_handler_after_uninterruptible_wait(void)
{
	memset(sReceived, 0, sizeof(sReceived));
	sReceiverJumped = 0;
	sReceiverReady = 0;
	sReport = create_port(2, "loader_checks report");
	struct sigaction action;
	memset(&action, 0, sizeof(action));
	action.sa_handler = on_usr2_receiver_jump;
	sigaction(SIGUSR2, &action, NULL);
	thread_id thread = spawn_thread(receiver, "receiver", B_NORMAL_PRIORITY, NULL);
	resume_thread(thread);
	WAIT_UNTIL(sReceiverReady && asleep(thread));
	send_signal(thread, SIGUSR2);
	int32 code = -1;
	char buf[8];
	memset(buf, 0, sizeof(buf));
	ssize_t early = read_port_etc(sReport, &code, buf, sizeof(buf), B_RELATIVE_TIMEOUT, 300000);
	status_t sent = send_data(thread, 9, "msg", 4);
	ssize_t got = early;
	if (early < 0)
		got = read_port_etc(sReport, &code, buf, sizeof(buf), B_RELATIVE_TIMEOUT, 10000000);
	if (got < 0)
		kill_thread(thread);
	status_t ignored;
	wait_for_thread(thread, &ignored);
	int ok = early == B_TIMED_OUT && sent == B_OK && got == (ssize_t)sizeof(buf) && code == 1
		&& memcmp(buf, "msg", 4) == 0;
	if (!ok)
		printf("     before the message: %ld; send_data %s; report %ld, jumped %d, \"%.3s\"\n",
			(long)early, strerror(sent), (long)got, (int)code, buf);
	CHECK("a handler during an uninterruptible wait runs once the call returns", ok);
	action.sa_handler = SIG_DFL;
	sigaction(SIGUSR2, &action, NULL);
	delete_port(sReport);
}

/* A team's parent in team_info: always a team (team.cpp:team_remove_team
   moves the children of a team that ends to the kernel team). The Linux
   parent (what monika's getppid reports) when that is a team, else the
   system team, as this runner's parent is a host process. */
static team_id
expected_parent(void)
{
	team_info parent;
	if (get_team_info(getppid(), &parent) == B_OK)
		return getppid();
	return get_team_info(B_SYSTEM_TEAM, &parent) == B_OK ? parent.team : -1;
}

/* The team_info fields the kernel fills (team.cpp:fill_team_info) that
   this team can check against its own calls. */
static int
team_info_is_mine(const team_info* info, size_t size, const char* what)
{
	int ok = info->team == getpid() && info->thread_count >= 1
		&& info->image_count >= 1 && info->uid == geteuid()
		&& info->gid == getegid();
	if (size > offsetof(team_info, real_uid)) {
		ok = ok && info->real_uid == getuid() && info->real_gid == getgid()
			&& info->group_id == getpgid(0) && info->session_id == getsid(0)
			&& info->parent == expected_parent()
			&& strcmp(info->name, "loader_checks") == 0
			&& info->start_time > 0 && info->start_time <= system_time();
	}
	if (!ok)
		printf("     %s: team %ld threads %ld images %ld uid %u/%u gid %u/%u"
			" group %ld session %ld parent %ld name \"%.32s\" start %lld\n",
			what, (long)info->team, (long)info->thread_count,
			(long)info->image_count, (unsigned)info->uid,
			(unsigned)info->real_uid, (unsigned)info->gid,
			(unsigned)info->real_gid, (long)info->group_id,
			(long)info->session_id, (long)info->parent, info->name,
			(long long)info->start_time);
	return ok;
}

/* Whether the bytes of a buffer from `from` on are all still `fill`. */
static int
untouched(const void* buffer, size_t from, size_t size, unsigned char fill)
{
	const unsigned char* bytes = buffer;
	for (size_t i = from; i < size; i++) {
		if (bytes[i] != fill)
			return 0;
	}
	return 1;
}

/* get_team_info and get_next_team_info take any size up to the current
   team_info's and copy only that many bytes (team.cpp:_user_get_team_info,
   _user_get_next_team_info: "size > sizeof(team_info)" is B_BAD_VALUE);
   fill_team_info fills the R1 fields only when the size reaches them.
   Callers built with the current headers pass sizeof(team_info), those
   built before R1 offsetof(team_info, real_uid). */
static void
check_team_info(void)
{
	const size_t sizes[] = { sizeof(team_info), offsetof(team_info, real_uid) };
	const char* names[] = { "the current team_info", "the old team_info" };
	team_info info;
	for (int i = 0; i < 2; i++) {
		char what[96];
		memset(&info, 0xa5, sizeof(info));
		status_t status = _get_team_info(B_CURRENT_TEAM, &info, sizes[i]);
		snprintf(what, sizeof(what), "get_team_info with %s (%zu bytes)", names[i], sizes[i]);
		if (status != B_OK)
			printf("     %s: %s\n", what, strerror(status));
		CHECK(what, status == B_OK && team_info_is_mine(&info, sizes[i], what)
			&& untouched(&info, sizes[i], sizeof(info), 0xa5));

		int32 cookie = 0;
		int found = 0, calls = 0;
		status = B_OK;
		while (calls++ < 100000) {
			memset(&info, 0xa5, sizeof(info));
			status = _get_next_team_info(&cookie, &info, sizes[i]);
			if (status != B_OK || info.team == getpid())
				break;
		}
		found = status == B_OK && info.team == getpid();
		snprintf(what, sizeof(what), "get_next_team_info with %s (%zu bytes)", names[i], sizes[i]);
		if (!found)
			printf("     %s: %s after %d calls\n", what, strerror(status), calls);
		CHECK(what, found && team_info_is_mine(&info, sizes[i], what)
			&& untouched(&info, sizes[i], sizeof(info), 0xa5));
	}
	team_info big[2];
	int32 cookie = 0;
	CHECK("get_team_info and get_next_team_info refuse a size above team_info's",
		_get_team_info(B_CURRENT_TEAM, big, sizeof(team_info) + 1) == B_BAD_VALUE
		&& _get_next_team_info(&cookie, big, sizeof(team_info) + 1) == B_BAD_VALUE);

	/* A child's parent is this team, and it started after this team. */
	team_info mine;
	get_team_info(B_CURRENT_TEAM, &mine);
	fflush(stdout);
	pid_t child = fork();
	if (child == 0) {
		team_info its;
		int ok = get_team_info(B_CURRENT_TEAM, &its) == B_OK
			&& its.team == getpid() && its.parent == getppid()
			&& its.start_time >= mine.start_time
			&& its.start_time <= system_time();
		_exit(ok ? 0 : 1);
	}
	int status = -1;
	waitpid(child, &status, 0);
	CHECK("a forked child's team_info names its parent and a later start",
		child > 0 && WIFEXITED(status) && WEXITSTATUS(status) == 0);
}

/* get_image_info and get_next_image_info take any size up to image_info's
   and copy only that much (image.cpp:_user_get_image_info,
   _user_get_next_image_info); the image_info before api_version and abi
   is the old one. */
static void
check_image_info(void)
{
	const size_t sizes[] = { sizeof(image_info), offsetof(image_info, api_version) };
	const char* names[] = { "the current image_info", "the old image_info" };
	for (int i = 0; i < 2; i++) {
		char what[96];
		image_info info;
		int32 cookie = 0;
		status_t status = B_OK;
		int calls = 0;
		while (calls++ < 10000) {
			memset(&info, 0xa5, sizeof(info));
			status = _get_next_image_info(B_CURRENT_TEAM, &cookie, &info, sizes[i]);
			if (status != B_OK || info.type == B_APP_IMAGE)
				break;
		}
		snprintf(what, sizeof(what), "get_next_image_info with %s (%zu bytes)", names[i], sizes[i]);
		if (status != B_OK || info.type != B_APP_IMAGE)
			printf("     %s: %s after %d calls\n", what, strerror(status), calls);
		CHECK(what, status == B_OK && info.type == B_APP_IMAGE
			&& untouched(&info, sizes[i], sizeof(info), 0xa5));
		image_id id = info.id;
		memset(&info, 0xa5, sizeof(info));
		status = _get_image_info(id, &info, sizes[i]);
		snprintf(what, sizeof(what), "get_image_info with %s (%zu bytes)", names[i], sizes[i]);
		if (status != B_OK)
			printf("     %s: %s\n", what, strerror(status));
		CHECK(what, status == B_OK && info.id == id && info.type == B_APP_IMAGE
			&& untouched(&info, sizes[i], sizeof(info), 0xa5));
	}
	image_info big[2];
	int32 cookie = 0;
	CHECK("get_image_info and get_next_image_info refuse a size above image_info's",
		_get_image_info(1, big, sizeof(image_info) + 1) == B_BAD_VALUE
		&& _get_next_image_info(B_CURRENT_TEAM, &cookie, big, sizeof(image_info) + 1)
			== B_BAD_VALUE);
}

int
main(int argc, char** argv)
{
	/* Line-buffered, so a run that hangs still shows its checks so far. */
	setvbuf(stdout, NULL, _IOLBF, 0);
	/* One check alone, for a loop (tests/guest/loader_check_loop.sh). */
	if (argc > 1) {
		if (strcmp(argv[1], "fork") == 0)
			check_fork_under_signal_lock();
		else if (strcmp(argv[1], "info") == 0) {
			check_team_info();
			check_image_info();
		}
		else {
			printf("unknown check %s\n", argv[1]);
			return 2;
		}
		printf("%d failure(s)\n", failures);
		return failures != 0;
	}
	check_descriptors();
	check_fork_under_signal_lock();
	check_two_waiters();
	check_profiler();
	check_handler_servercall(SA_RESTART, "SA_RESTART");
	check_handler_servercall(0, "no SA_RESTART");
	check_jump_out_of_wait();
	check_jump_then_deeper_call();
	check_handler_servercall_on_altstack();
	check_realtime_signal();
	check_child_exit_after_refused_clone();
	check_set_area_protection_on_data_areas();
	check_page_protections();
	check_shared_area_protections();
	check_page_execute();
	check_restart_keeps_timeout();
	check_handler_after_uninterruptible_wait();
	check_team_info();
	check_image_info();
	/* Last: before the fix, it leaves the thread's servercalls failing. */
	check_altstack_jumps();
	printf("%d failure(s)\n", failures);
	return failures != 0;
}
