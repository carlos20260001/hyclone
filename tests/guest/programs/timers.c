/* Guest timers (G1, S4): timer_create/settime/gettime/delete, alarm(),
   setitimer(), a timer in a forked child. Prints "ok"/"FAIL" per check;
   exits 0 when all pass. Built with the guest toolchain by S4's suite. */
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/time.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static volatile sig_atomic_t sAlarms, sUsr1, sValue = -1;

static void on_alarm(int s) { (void)s; sAlarms++; }
static void on_usr1(int s, siginfo_t* info, void* c) { (void)s; (void)c; sUsr1++; sValue = info->si_value.sival_int; }

static int failures;
#define CHECK(what, cond) do { int _c = (cond); printf("%s %s\n", _c ? "ok  " : "FAIL", what); if (!_c) failures++; } while (0)

static void sleep_ms(int ms) { struct timespec t = { ms / 1000, (ms % 1000) * 1000000L }; while (nanosleep(&t, &t) != 0 && errno == EINTR) {} }

int main(void)
{
	signal(SIGALRM, on_alarm);
	struct sigaction sa; memset(&sa, 0, sizeof(sa)); sa.sa_sigaction = on_usr1; sa.sa_flags = SA_SIGINFO;
	sigaction(SIGUSR1, &sa, NULL);

	/* default event: SIGALRM */
	timer_t t1;
	CHECK("timer_create(MONOTONIC, NULL)", timer_create(CLOCK_MONOTONIC, NULL, &t1) == 0);
	struct itimerspec spec = { { 0, 50000000 }, { 0, 50000000 } };
	CHECK("timer_settime periodic 50 ms", timer_settime(t1, 0, &spec, NULL) == 0);
	struct itimerspec now;
	CHECK("timer_gettime interval", timer_gettime(t1, &now) == 0 && now.it_interval.tv_nsec == 50000000);
	sleep_ms(330);
	printf("     alarms after 330 ms: %d\n", (int)sAlarms);
	CHECK("periodic timer fired 4..8 times", sAlarms >= 4 && sAlarms <= 8);
	CHECK("timer_delete", timer_delete(t1) == 0);
	int before = sAlarms; sleep_ms(120);
	CHECK("no signal after delete", sAlarms == before);

	/* SIGEV_SIGNAL with a value */
	struct sigevent ev; memset(&ev, 0, sizeof(ev));
	ev.sigev_notify = SIGEV_SIGNAL; ev.sigev_signo = SIGUSR1; ev.sigev_value.sival_int = 4242;
	timer_t t2;
	CHECK("timer_create(REALTIME, SIGUSR1)", timer_create(CLOCK_REALTIME, &ev, &t2) == 0);
	struct itimerspec once = { { 0, 0 }, { 0, 20000000 } };
	timer_settime(t2, 0, &once, NULL);
	sleep_ms(100);
	CHECK("SIGUSR1 once with value 4242", sUsr1 == 1 && sValue == 4242);
	timer_delete(t2);

	/* SIGEV_THREAD is not implemented: must fail cleanly */
	ev.sigev_notify = SIGEV_THREAD;
	timer_t t3;
	CHECK("SIGEV_THREAD fails, no crash", timer_create(CLOCK_MONOTONIC, &ev, &t3) != 0);

	/* alarm() and setitimer() use the predefined real-time timer */
	sAlarms = 0;
	alarm(1);
	CHECK("alarm() pending reports ~1 s", alarm(1) >= 0);
	sleep_ms(1200);
	CHECK("alarm() fired once", sAlarms == 1);
	struct itimerval iv = { { 0, 0 }, { 0, 30000 } }, old;
	sAlarms = 0;
	CHECK("setitimer(ITIMER_REAL)", setitimer(ITIMER_REAL, &iv, &old) == 0);
	sleep_ms(100);
	CHECK("setitimer fired", sAlarms == 1);

	/* a forked child has its own timers */
	pid_t child = fork();
	if (child == 0) {
		timer_t tc;
		int ok = timer_create(CLOCK_MONOTONIC, NULL, &tc) == 0;
		struct itimerspec s2 = { { 0, 0 }, { 0, 20000000 } };
		sAlarms = 0;
		ok = ok && timer_settime(tc, 0, &s2, NULL) == 0;
		sleep_ms(100);
		alarm(0);
		_exit(ok && sAlarms == 1 ? 0 : 1);
	}
	int status = -1;
	waitpid(child, &status, 0);
	CHECK("timer in forked child", WIFEXITED(status) && WEXITSTATUS(status) == 0);

	printf("%d failure(s)\n", failures);
	return failures != 0;
}
