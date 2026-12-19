#include "Transformer.h"
_BEGIN_ICON_NAMESPACE
class AffineTransformer : public Transformer {
public:
	AffineTransformer(VertexSource& s) : Transformer(s) {}
};
_END_ICON_NAMESPACE
