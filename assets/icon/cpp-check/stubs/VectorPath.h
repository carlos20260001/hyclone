#ifndef STUB_VECTOR_PATH_H
#define STUB_VECTOR_PATH_H
#include <vector>
#include <Point.h>
#include <SupportDefs.h>
#include "IconBuild.h"
_BEGIN_ICON_NAMESPACE
// Records the control points the importer adds.  CleanUp() is a no-op
// here: the real one only drops coincident duplicate points, and the check
// compares the points as stored in the file.
class VectorPath {
public:
	struct ControlPoint { BPoint point, in, out; };
	VectorPath() : fClosed(false) {}
	bool AddPoint(BPoint p)
		{ ControlPoint c = { p, p, p }; fPoints.push_back(c); return true; }
	bool AddPoint(const BPoint& p, const BPoint& in, const BPoint& out,
			bool connected)
		{ (void)connected; ControlPoint c = { p, in, out };
		  fPoints.push_back(c); return true; }
	bool GetPointsAt(int32 index, BPoint& p, BPoint& in, BPoint& out) const
		{ if (index < 0 || index >= (int32)fPoints.size()) return false;
		  p = fPoints[index].point; in = fPoints[index].in;
		  out = fPoints[index].out; return true; }
	void CleanUp() {}
	void SetClosed(bool closed) { fClosed = closed; }
	std::vector<ControlPoint> fPoints;
	bool fClosed;
};
_END_ICON_NAMESPACE
#endif
