# TinyCC compiler-probe provenance

The compiler probe builds TinyCC `libtcc` from
[`TinyCC/tinycc`](https://github.com/TinyCC/tinycc) at commit
`79ba990875c3c316f8cd06672896063e38f40887` (branch `mob`, observed 2026-12-10).
The packaging script rejects any other source revision or dirty tree.

The Android ARM64 app links the `libtcc` shared library built from upstream's
`libtcc.c` amalgamation, `libtcc.h`, `tcc.h`, and the source files `libtcc.c`
includes for `TCC_TARGET_ARM64`: `tccpp.c`, `tccgen.c`, `tccdbg.c`, `tccasm.c`,
`tccelf.c`, `tccrun.c`, `arm64-gen.c`, `arm64-link.c`, and `arm64-asm.c`. The
probe compiles only its authored `compiler_fixture.c`; it does not compile or
package game-derived source or binary content. It uses TinyCC's `-nostdlib` mode
because this authored fixture has no runtime library references; this does not
demonstrate that the selected base's larger C output can build without a
packaged compiler runtime library.

## File-level license terms in the ARM64 `libtcc.so` closure

- `libtcc.c`, `tcc.h`, `tccpp.c`, `tccgen.c`, `tccdbg.c`, `tccasm.c`,
  `tccelf.c`, and `tccrun.c` carry Fabrice Bellard's header licensing them under
  the GNU Lesser General Public License version 2 or (at your option) any later
  version (`LGPL-2.0-or-later`). Upstream's `COPYING` file contains the LGPL-2.1
  text.
- `libtcc.h`, `arm64-link.c`, and `arm64-asm.c` carry no separate file-level
  license header and are distributed under the repository's `COPYING` (LGPL-2.1)
  and the contributor declarations in `RELICENSING`.
- `arm64-gen.c` (SHA-256
  `57d352df0cbe6c230d574914ee77fd496bbfc16885a91c45c05e65362611311e` at the
  pinned commit) carries a distinct permissive notice from Edmund Grimley Evans
  that requires preserving both the copyright notice and permission notice:

```c
/*
 *  A64 code generator for TCC
 *
 *  Copyright (c) 2014-2015 Edmund Grimley Evans
 *
 * Copying and distribution of this file, with or without modification,
 * are permitted in any medium without royalty provided the copyright
 * notice and this notice are preserved.  This file is offered as-is,
 * without any warranty.
 */
```

APK packaging retains this provenance record (`TinyCC-PROVENANCE.md`), the
pinned `COPYING` (`TinyCC-COPYING`), `RELICENSING` (`TinyCC-RELICENSING`), and
the extracted verbatim `arm64-gen.c` header (`TinyCC-arm64-gen-NOTICE`) under
`assets/licenses/`. This probe does not make a production distribution or
complete license-compatibility determination.
