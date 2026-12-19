#include "Transformer.h"
_BEGIN_ICON_NAMESPACE
class PerspectiveTransformer : public Transformer {
public:
	PerspectiveTransformer(VertexSource& s, Shape*) : Transformer(s) {}
};
_END_ICON_NAMESPACE
