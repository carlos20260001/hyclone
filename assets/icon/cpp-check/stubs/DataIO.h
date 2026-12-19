#ifndef STUB_DATA_IO_H
#define STUB_DATA_IO_H
#include <SupportDefs.h>
class BPositionIO {
public:
	virtual ~BPositionIO() {}
	virtual ssize_t Read(void* buffer, size_t size) = 0;
	virtual off_t Seek(off_t position, uint32 seekMode) = 0;
};
#endif
