// Minimal stand-in for the system's SupportDefs.h, enough to compile the
// icon library's flat icon importer on Linux for the HVIF check.
#ifndef STUB_SUPPORT_DEFS_H
#define STUB_SUPPORT_DEFS_H
#include <stddef.h>
#include <stdint.h>
#include <string.h>
#include <sys/types.h>
typedef int8_t int8;
typedef uint8_t uint8;
typedef int16_t int16;
typedef uint16_t uint16;
typedef int32_t int32;
typedef uint32_t uint32;
typedef int64_t int64;
typedef uint64_t uint64;
typedef int32 status_t;
enum {
	B_OK = 0,
	B_ERROR = -1,
	B_NO_MEMORY = -2147483647 - 1,
	B_BAD_VALUE = -2147483647 + 4,
	B_BAD_TYPE = -2147483647 + 5
};
struct rgb_color {
	uint8 red;
	uint8 green;
	uint8 blue;
	uint8 alpha;
};
#endif
