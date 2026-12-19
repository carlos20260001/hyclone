#ifndef STUB_TRANSFORMER_H
#define STUB_TRANSFORMER_H
#include "IconBuild.h"
namespace agg {
enum line_join_e { miter_join = 0 };
enum line_cap_e { butt_cap = 0 };
}
_BEGIN_ICON_NAMESPACE
class VertexSource {};
class Shape;
// The icon does not use transformers; these only let the importer compile.
class Transformer {
public:
	Transformer(VertexSource&) {}
	virtual ~Transformer() {}
	void load_from(const double*) {}
	void width(double) {}
	void line_join(agg::line_join_e) {}
	void line_cap(agg::line_cap_e) {}
	void miter_limit(double) {}
};
_END_ICON_NAMESPACE
#endif
