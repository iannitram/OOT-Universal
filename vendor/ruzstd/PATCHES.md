# Local compatibility patch

This directory contains `ruzstd` 0.9.1 from KillingSpark's MIT-licensed
[`zstd-rs` source commit `aa145e8757c6982aab6a8336d3bba43d1a4c6fae`](https://github.com/KillingSpark/zstd-rs/tree/aa145e8757c6982aab6a8336d3bba43d1a4c6fae/ruzstd).
The upstream source, `LICENSE`, and README are retained here.

The local patch rejects decoded block output larger than the Zstandard block
maximum (`min(frame window, 128 KiB)`) before appending literals. Upstream 0.9.1
checks sequence output but misses literals-only blocks and trailing literals
in sequence blocks. The local copy uses `README.md` and updates the manifest
and `include_str!` paths so case-sensitive hosts resolve the copied file. No
other decoder behavior is intentionally changed.
