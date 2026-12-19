# HyClone application icon

![preview sheet](preview/sheet.png)

## Concept

A program and its clone. The rear window (cool blue) is a program in its
home system; the front window (warm amber) is the same program running again
in another world, one step closer to the viewer, and its prompt shows that it
is a working program, not a picture of one.

At 16 px the icon reads as two overlapping windows, blue behind amber; at
64 px the title bars, the shadow and the prompt appear.

## Style

- 64 x 64 design grid. Both windows lean slightly away to the right (their
  right edges are shorter), and the light comes from the top left.
- Every piece has a dark outline, drawn as a slightly larger shape behind
  it, so the format needs no stroke transformer.
- 8 shapes, 8 paths, 7 styles. Original artwork, with no text and no logo
  of any product.

## Colours

| Part | Colour |
|---|---|
| Outline (both windows) | `#1d2130` |
| Rear window body | gradient `#badcff` to `#306acc` (top left to bottom right) |
| Rear window title bar | gradient `#2e5cb2` to `#163074` |
| Front window body | gradient `#ffe49a` to `#e8781c` (top left to bottom right) |
| Front window title bar | gradient `#c8561a` to `#8a300c` |
| Shadow of the front window | black at 80/255 opacity, offset 2 units |
| Prompt | `#3c1a06` |

The gradients blend along the icon library's smooth S curve; the SVG
carries extra stops that sample that curve, so both files look the same.

## Files

| File | What |
|---|---|
| `hyclone.svg` | The icon as SVG (generated, viewBox 0 0 64 64, no bitmaps, no scripts, no external references) |
| `hyclone.hvif` | The icon in the system's vector icon format (generated) |
| `make_hvif.py` | The one description of the icon, the SVG and HVIF writers, an HVIF reader, the round-trip check and the preview renderer |
| `cpp-check/` | Compiles the icon library's own HVIF reader and compares what it reads with `make_hvif.py --dump` |
| `preview/` | `svg-N.png` and `hvif-N.png` at 16, 32, 64 and 256 px, and `sheet.png` (both renders on a light and a dark backdrop, with 16 and 32 px also enlarged 4x) |

## Regenerating

Edit `build_design()` in `make_hvif.py`, then:

```
python3 -I assets/icon/make_hvif.py           # write the SVG, HVIF and previews
python3 -I assets/icon/make_hvif.py --check   # fail if the files are out of date
assets/icon/cpp-check/run.sh [ICON_LIBRARY_DIR] [IMAGE]
```

The script uses the Python standard library only. It:

1. snaps every coordinate to a value HVIF stores exactly (whole numbers from
   -32 to 95 in one byte, otherwise steps of 1/102 in two bytes) and every
   gradient matrix to the format's 24-bit float, so both files carry the same
   numbers;
2. writes the HVIF (magic `ncif`, then styles, paths and shapes, choosing
   the shortest path encoding for each path) and the SVG;
3. decodes the HVIF with a separate reader that follows the library's
   `FlatIconImporter` step by step, and checks the result against the design;
4. reads the SVG back, renders the SVG and the decoded HVIF with a small
   anti-aliased rasterizer, and fails if the two renders differ by more than
   8/255 in any channel or 1/255 on average.

`cpp-check/run.sh` needs podman and the build image
(`localhost/hyclone-objects-env` by default). It compiles the library's
`FlatIconImporter.cpp`, `FlatIconFormat.cpp`, `LittleEndianBuffer.cpp` and
`PathCommandQueue.cpp` unchanged, against the stand-in headers in
`cpp-check/stubs/`, with `--network=none`, loads `hyclone.hvif` with them
and diffs the result with `make_hvif.py --dump`. The icon library directory
defaults to `~/github/hyclone-deps/airos/src/libs/icon`.

The previews are approximations: the rasterizer does not apply the
library's 2.2 gamma table to the gradient colours.

## Licence

MIT, the same as the rest of the repository; see [`LICENSE.md`](../../LICENSE.md).
