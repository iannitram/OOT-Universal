# TinyCC compiler-probe provenance

The compiler probe builds TinyCC `libtcc` from
[`TinyCC/tinycc`](https://github.com/TinyCC/tinycc) at commit
`79ba990875c3c316f8cd06672896063e38f40887` (branch `mob`, observed 2026-12-10).
The packaging script rejects any other source revision.

The Android ARM64 app links the `libtcc` shared library built from upstream's
`libtcc.c` amalgamation, `libtcc.h`, and the source files it includes, including
the ARM64 backend and `tccrun.c`. The probe compiles only its authored
`compiler_fixture.c`; it does not compile or package game-derived source or
binary content. It uses TinyCC's `-nostdlib` mode because this authored fixture
has no runtime library references; this does not demonstrate that the selected
base's larger C output can build without a packaged compiler runtime library.

Upstream identifies TinyCC as LGPL-2.1; `libtcc.c` says LGPL version 2 or later.
The upstream `RELICENSING` record at this revision lists ARM64 contributors'
relicense declarations, but file-level license headers still govern the exact
compiled source closure. APK packaging retains the pinned `COPYING` and
`RELICENSING` texts as assets. This probe does not make a production
distribution or complete license-compatibility determination.
