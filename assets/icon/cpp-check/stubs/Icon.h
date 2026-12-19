#ifndef STUB_ICON_H
#define STUB_ICON_H
#include "Container.h"
#include "Shape.h"
#include "Style.h"
#include "VectorPath.h"
_BEGIN_ICON_NAMESPACE
class Icon {
public:
	Container<Style>* Styles() { return &fStyles; }
	Container<VectorPath>* Paths() { return &fPaths; }
	Container<Shape>* Shapes() { return &fShapes; }
	Container<Style> fStyles;
	Container<VectorPath> fPaths;
	Container<Shape> fShapes;
};
_END_ICON_NAMESPACE
#endif
