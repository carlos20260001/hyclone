// Prints what the current C++ conversion functions (monika/linux) return for a
// fixed set of inputs: "<table> <input> <output>", values in decimal.
// `xtask fixtures` stores the output; hyclone-convert's tests require the Rust
// functions to return the same for every line.
#include <cstdio>
#include <cstdlib>

#include "errno_conversion.h"
#include "fcntl_conversion.h"

// monika's debug hooks, which the conversion code calls on bad input.
void panic(const char*) { std::abort(); }
void trace(const char*) { }

int main()
{
    for (int e = -2; e <= 200; e++)
        std::printf("errno_linux_to_b %d %d\n", e, LinuxToB(e));

    // Every access mode, alone and with each single other bit.
    for (int mode = 0; mode <= 3; mode++) {
        std::printf("oflags_b_to_linux %d %d\n", mode, OFlagsBToLinux(mode));
        std::printf("oflags_linux_to_b %d %d\n", mode, OFlagsLinuxToB(mode));
        for (int bit = 2; bit < 31; bit++) {
            int flags = mode | (1 << bit);
            std::printf("oflags_b_to_linux %d %d\n", flags, OFlagsBToLinux(flags));
            std::printf("oflags_linux_to_b %d %d\n", flags, OFlagsLinuxToB(flags));
        }
    }

    for (int s = -1; s <= 4; s++) {
        std::printf("seek_b_to_linux %d %d\n", s, SeekTypeBToLinux(s));
        std::printf("seek_linux_to_b %d %d\n", s, SeekTypeLinuxToB(s));
    }
    return 0;
}
