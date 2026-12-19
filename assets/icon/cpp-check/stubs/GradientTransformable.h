#ifndef STUB_GRADIENT_TRANSFORMABLE_H
#define STUB_GRADIENT_TRANSFORMABLE_H
#include <vector>
#include <SupportDefs.h>
#include "Transformable.h"
_BEGIN_ICON_NAMESPACE
enum gradients_type {
	GRADIENT_LINEAR = 0,
	GRADIENT_CIRCULAR,
	GRADIENT_DIAMOND,
	GRADIENT_CONIC,
	GRADIENT_XY,
	GRADIENT_SQRT_XY
};
class Gradient : public Transformable {
public:
	struct Stop { rgb_color color; float offset; };
	Gradient(bool empty = false) : fType(GRADIENT_LINEAR) { (void)empty; }
	void SetType(gradients_type type) { fType = type; }
	void AddColor(const rgb_color& color, float offset)
		{ Stop s = { color, offset }; fStops.push_back(s); }
	gradients_type fType;
	std::vector<Stop> fStops;
};
_END_ICON_NAMESPACE
#endif
