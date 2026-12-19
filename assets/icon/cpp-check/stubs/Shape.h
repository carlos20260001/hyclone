#ifndef STUB_SHAPE_H
#define STUB_SHAPE_H
#include <SupportDefs.h>
#include "Container.h"
#include "Transformable.h"
#include "Transformer.h"
_BEGIN_ICON_NAMESPACE
class Style;
class Shape : public Transformable {
public:
	Shape(Style* style) : fStyle(style), fHinting(false),
		fMinScale(0), fMaxScale(4) {}
	virtual ~Shape() {}
	status_t InitCheck() const { return B_OK; }
	void SetHinting(bool hinting) { fHinting = hinting; }
	void SetMinVisibilityScale(float s) { fMinScale = s; }
	void SetMaxVisibilityScale(float s) { fMaxScale = s; }
	Container<Transformer>* Transformers() { return &fTransformers; }
	::BPrivate::Icon::VertexSource& VertexSource() { return fSource; }
	Style* fStyle;
	bool fHinting;
	float fMinScale, fMaxScale;
	Container<Transformer> fTransformers;
	::BPrivate::Icon::VertexSource fSource;
};
_END_ICON_NAMESPACE
#endif
