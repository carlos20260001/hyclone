#!/usr/bin/env python3
"""Lists every unsafe site of the Rust loader (docs/rust/LOADER.md §4).

usage: python3 -I tools/loader-unsafe.py [--markdown]

A site is an `unsafe` block, `unsafe impl`, `#[unsafe(...)]` attribute,
`unsafe extern "C" fn` definition or `unsafe extern` block, in
crates/haiku-loader and crates/hyclone-loader-core. Prints `file:line`,
the enclosing function and the first line of the SAFETY comment, and the
total. Comment lines and `unsafe extern "C" fn(...)` pointer types are
not sites.
"""
import pathlib, re, sys

root = pathlib.Path(__file__).resolve().parent.parent
site = re.compile(r'\bunsafe\s*\{|\bunsafe impl\b|#\[unsafe\(|\bunsafe extern "C" fn \w+|\bunsafe extern "C" \{')
fn = re.compile(r'^\s*(?:pub(?:\([^)]*\))? )?(?:const )?(?:unsafe )?(?:extern "C" )?fn (\w+)|^\s*(?:pub )?(?:static|const) (\w+)')
rows = []
for crate in ("haiku-loader", "hyclone-loader-core"):
    for path in sorted((root / "crates" / crate / "src").rglob("*.rs")):
        lines = path.read_text().splitlines()
        current, safety = "-", ""
        for number, line in enumerate(lines, 1):
            stripped = line.strip()
            m = fn.match(line)
            if m:
                current = m.group(1) or m.group(2)
            if stripped.startswith("// SAFETY:"):
                safety = stripped[len("// SAFETY:"):].strip()
            if stripped.startswith("//"):
                continue
            for _ in site.finditer(line):
                rows.append((f"{path.relative_to(root)}:{number}", current, safety))
                safety = ""
if "--markdown" in sys.argv:
    print("| Site | In | SAFETY (first line) |")
    print("|---|---|---|")
    for where, name, safety in rows:
        print(f"| `{where}` | `{name}` | {safety or '(see the function documentation)'} |")
else:
    for where, name, safety in rows:
        print(f"{where}\t{name}\t{safety}")
print(f"\nTotal: {len(rows)}")
