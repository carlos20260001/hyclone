/*
 * Loads an HVIF file with the icon library's own FlatIconImporter (compiled
 * against the small stand-in headers in stubs/) and prints what it read, in
 * the format of "make_hvif.py --dump".  Part of the HyClone icon check.
 */
#include <stdio.h>
#include <stdlib.h>

#include "FlatIconImporter.h"
#include "Icon.h"
#include "PathSourceShape.h"
#include "Style.h"
#include "VectorPath.h"

using namespace BPrivate::Icon;

static void
print_point(const BPoint& p)
{
	printf(" %.4f %.4f", p.x, p.y);
}

int
main(int argc, char** argv)
{
	if (argc != 2) {
		fprintf(stderr, "usage: %s file.hvif\n", argv[0]);
		return 2;
	}
	FILE* file = fopen(argv[1], "rb");
	if (file == NULL) {
		perror(argv[1]);
		return 2;
	}
	static uint8 data[256 * 1024];
	size_t size = fread(data, 1, sizeof(data), file);
	fclose(file);

	Icon icon;
	FlatIconImporter importer;
	status_t status = importer.Import(&icon, data, size);
	if (status != B_OK) {
		printf("import failed: %d\n", (int)status);
		return 1;
	}

	for (int32 i = 0; i < icon.Styles()->CountItems(); i++) {
		Style* style = icon.Styles()->ItemAt(i);
		if (!style->fHasGradient) {
			rgb_color c = style->fColor;
			printf("style solid %d %d %d %d\n", c.red, c.green, c.blue,
				c.alpha);
			continue;
		}
		const Gradient& g = style->fGradient;
		printf("style gradient %d matrix", (int)g.fType);
		if (g.fLoaded) {
			for (int k = 0; k < 6; k++)
				printf(" %.9g", g.fMatrix[k]);
		} else
			printf(" none");
		printf(" stops");
		for (size_t k = 0; k < g.fStops.size(); k++) {
			const Gradient::Stop& s = g.fStops[k];
			printf(" %d:%d,%d,%d,%d", (int)(s.offset * 255.0 + 0.5),
				s.color.red, s.color.green, s.color.blue, s.color.alpha);
		}
		printf("\n");
	}

	for (int32 i = 0; i < icon.Paths()->CountItems(); i++) {
		VectorPath* path = icon.Paths()->ItemAt(i);
		printf("path closed %d points %d\n", path->fClosed ? 1 : 0,
			(int)path->fPoints.size());
		for (size_t k = 0; k < path->fPoints.size(); k++) {
			printf(" pt");
			print_point(path->fPoints[k].point);
			print_point(path->fPoints[k].in);
			print_point(path->fPoints[k].out);
			printf("\n");
		}
	}

	for (int32 i = 0; i < icon.Shapes()->CountItems(); i++) {
		PathSourceShape* shape
			= static_cast<PathSourceShape*>(icon.Shapes()->ItemAt(i));
		printf("shape style %d paths", (int)icon.Styles()->IndexOf(
			shape->fStyle));
		for (int32 k = 0; k < shape->Paths()->CountItems(); k++)
			printf(" %d", (int)icon.Paths()->IndexOf(
				shape->Paths()->ItemAt(k)));
		printf(" hinting %d", shape->fHinting ? 1 : 0);
		if (shape->fTranslated)
			printf(" translate %.4f %.4f", shape->fTx, shape->fTy);
		else
			printf(" translate none");
		printf(" matrix %s transformers %d\n",
			shape->fLoaded ? "set" : "none",
			(int)shape->Transformers()->CountItems());
	}
	return 0;
}
