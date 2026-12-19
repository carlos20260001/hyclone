#ifndef STUB_POINT_H
#define STUB_POINT_H
class BPoint {
public:
	float x, y;
	BPoint() : x(0), y(0) {}
	BPoint(float x, float y) : x(x), y(y) {}
	bool operator==(const BPoint& o) const { return x == o.x && y == o.y; }
};
#define B_ORIGIN BPoint(0, 0)
#endif
