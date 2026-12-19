#ifndef STUB_STYLE_H
#define STUB_STYLE_H
#include <SupportDefs.h>
#include "GradientTransformable.h"
_BEGIN_ICON_NAMESPACE
class Style {
public:
	Style() : fHasGradient(false) { fColor.red = fColor.green
		= fColor.blue = fColor.alpha = 0; }
	Style(const rgb_color& color) : fColor(color), fHasGradient(false) {}
	void SetGradient(const Gradient* gradient)
		{ if (gradient) { fGradient = *gradient; fHasGradient = true; } }
	rgb_color fColor;
	bool fHasGradient;
	Gradient fGradient;
};
_END_ICON_NAMESPACE
#endif
