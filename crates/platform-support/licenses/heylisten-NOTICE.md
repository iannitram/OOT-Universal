# Sacrappy/HeyListen Attribution Notice (`crates/platform-support/src/linux_udmabuf.rs`)

`crates/platform-support/src/linux_udmabuf.rs` adapts the Linux `/dev/udmabuf`
preflight checks and remediation diagnostics from:

- **Sacrappy/HeyListen** (`https://github.com/Sacrappy/HeyListen`)
  - File: `engine/host/hos_main.c`
  - Reviewed commit: `06860a060e4d738fbd4d42b36d11e164472768cd` (branch snapshot `ebb33f6f309652627bb715c10f0cbff6cab2f530`)
  - Licence: GNU General Public License v3.0 or later (`GPL-3.0-or-later`)
  - Copyright (C) 2026 NotRexed and the Hookshot contributors
  - Copyright (C) 2026 the Longshot contributors
  - Copyright (C) 2026 Sacrappy and the HeyListen contributors

Combined with the `/sys/module/udmabuf/parameters/size_limit_mb > 0` check from
the pinned base:

- **pixl27/ProjectReLink** (`https://github.com/pixl27/ProjectReLink`)
  - File: `host/hos_main.c`
  - Pinned commit: `16cba0845075868d211c63674156fa37401d852e` (`v0.7.9.2`)
  - Licence: GNU General Public License v3.0 or later (`GPL-3.0-or-later`)
  - Copyright (C) 2026 pixl27 and the ProjectReLink contributors

The full verbatim text of the GNU General Public License, Version 3 (29 June 2007)
is provided in the repository root `LICENSE` file, in
`crates/platform-support/licenses/GPL-3.0.txt`, and in `licenses/NOTICE.txt`
Section 1.
