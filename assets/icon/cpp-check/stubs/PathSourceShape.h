#ifndef STUB_PATH_SOURCE_SHAPE_H
#define STUB_PATH_SOURCE_SHAPE_H
#include "Shape.h"
#include "VectorPath.h"
_BEGIN_ICON_NAMESPACE
class PathSourceShape : public Shape {
public:
	PathSourceShape(Style* style) : Shape(style) {}
	Container<VectorPath>* Paths() { return &fPaths; }
	Container<VectorPath> fPaths;
};
_END_ICON_NAMESPACE
#endif
