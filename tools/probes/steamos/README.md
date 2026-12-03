# SteamOS native portability probe

This probe carries a narrow Linux fix against Project ReLink v0.7.9.2, commit
`16cba0845075868d211c63674156fa37401d852e`. The patch changes only these four
files from that public revision:

- `gpu/vk/vk_draw.cpp` and `gpu/vk/vk_main.cpp`: include `<cmath>` for the
  qualified `std::fabs` and `std::floor` calls used by the Linux build.
- `host/posix/windows.h` and `host/posix/gdi_posix.c`: define the POSIX GDI
  region API used by the runtime, copy a selected rectangular clip into its
  device context, reset it for a NULL region, report invalid handles without
  changing the previous selection, and apply the clip to fills and text. It
  also defines `FW_HEAVY` as 900 and `VK_SCROLL` as 0x91, matching Win32.

The patch file preserves the ReLink source and licensing headers. ReLink is
GPL-3.0; see the [pinned upstream license](https://github.com/pixl27/ProjectReLink/blob/16cba0845075868d211c63674156fa37401d852e/LICENSE)
and retain its notices when using these changes. The added fixture and helper
are original probe code.

## Verify and apply

Run the helper against a clean checkout of the exact pinned public revision.
The default command verifies the revision (when the source is a Git checkout),
all four donor SHA-256 values, patch applicability, and the patched file hashes
without changing the source tree:

```sh
python3 tools/probes/steamos/apply_relink_portability_patch.py \
  --source /path/to/relink-v0.7.9.2
```

After reviewing the patch, add `--apply` to apply it. All four donor files and
the staged patch output are validated before the helper writes any of the four
target files:

```sh
python3 tools/probes/steamos/apply_relink_portability_patch.py \
  --source /path/to/relink-v0.7.9.2 --apply
```

The helper rejects source files that do not match the pinned hashes. It does
not access game inputs or build artifacts. It requires Python 3, Git, and
`git apply`.

## Synthetic GDI check

With Clang, pthreads, and the public ReLink source files available, run:

```sh
tools/probes/steamos/run_relink_portability_probe.sh /path/to/relink-v0.7.9.2
```

The script copies only the four verified donor files and ReLink's public
`third_party/stb/stb_truetype.h` into a temporary directory. It patches that
copy, compiles `test_gdi_clip.c` plus `gdi_posix.c` using
`-Wall -Wextra -Werror`, plus `-Wno-unused-function` for unused static
functions in the pinned `stb_truetype.h` implementation, and runs the result. The text case requires the
system's DejaVu Sans regular and bold fonts at
`/usr/share/fonts/TTF/DejaVuSans.ttf` and
`/usr/share/fonts/TTF/DejaVuSans-Bold.ttf`; a missing font is an explicit
fixture setup failure, not a silent pass.

The fixture also compile-time checks the Win32 values of `FW_HEAVY` and
`VK_SCROLL`, documented by Microsoft's [font-weight](https://learn.microsoft.com/en-us/windows/win32/api/tom/nf-tom-itextfont-getweight)
and [virtual-key code](https://learn.microsoft.com/en-us/windows/win32/inputdev/virtual-key-codes)
references. This does not add a Linux Scroll Lock input mapping; physical Scroll Lock input
acceptance remains unverified.

Coverage includes RGB byte extraction; copied region ownership after deleting
the region handle; inverted, zero-area, partially out-of-bounds, and fully
out-of-bounds rectangles; clip replacement and NULL reset; preservation of the
old clip after a wrong-type handle; fill clipping; and text clipping compared
pixel-for-pixel with an unclipped rendered glyph.

This is a synthetic API and compilation check. It does not validate the full
native game build, Vulkan rendering, game behavior, or device runtime.
