/* Preloaded into the kernel tests by tests/guest/kernel_behaviour.sh
   (LD_PRELOAD): makes standard output and error line-buffered, so that a
   test killed at its timeout has written every line it printed. Changes
   nothing else. */
#include <stdio.h>

static void __attribute__((constructor))
kernel_behaviour_line_buffering(void)
{
	setvbuf(stdout, NULL, _IOLBF, 0);
	setvbuf(stderr, NULL, _IONBF, 0);
}
