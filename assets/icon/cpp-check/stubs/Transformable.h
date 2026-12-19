#ifndef STUB_TRANSFORMABLE_H
#define STUB_TRANSFORMABLE_H
#include <Point.h>
#include "IconBuild.h"
_BEGIN_ICON_NAMESPACE
// Records what the importer loads; agg order sx, shy, shx, sy, tx, ty.
class Transformable {
public:
	enum { matrix_size = 6 };
	Transformable() : fLoaded(false), fTranslated(false), fTx(0), fTy(0)
		{ for (int i = 0; i < matrix_size; i++) fMatrix[i] = 0; }
	virtual ~Transformable() {}
	void LoadFrom(const double matrix[matrix_size])
		{ for (int i = 0; i < matrix_size; i++) fMatrix[i] = matrix[i];
		  fLoaded = true; }
	void TranslateBy(BPoint t)
		{ fTx += t.x; fTy += t.y; fTranslated = true; }
	bool fLoaded;
	bool fTranslated;
	double fMatrix[matrix_size];
	double fTx, fTy;
};
_END_ICON_NAMESPACE
#endif
