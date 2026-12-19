// Stand-in: the check runs on a little-endian host only.
#ifndef STUB_BYTE_ORDER_H
#define STUB_BYTE_ORDER_H
#if __BYTE_ORDER__ != __ORDER_LITTLE_ENDIAN__
#error "the HVIF check stubs assume a little-endian host"
#endif
#define B_HOST_TO_LENDIAN_INT16(x) (x)
#define B_HOST_TO_LENDIAN_INT32(x) (x)
#define B_HOST_TO_LENDIAN_FLOAT(x) (x)
#define B_HOST_TO_LENDIAN_DOUBLE(x) (x)
#define B_LENDIAN_TO_HOST_INT16(x) (x)
#define B_LENDIAN_TO_HOST_INT32(x) (x)
#define B_LENDIAN_TO_HOST_FLOAT(x) (x)
#define B_LENDIAN_TO_HOST_DOUBLE(x) (x)
#endif
