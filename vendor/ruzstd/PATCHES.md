# Local compatibility patch

This directory contains `ruzstd` 0.9.1 from KillingSpark's MIT-licensed
[`zstd-rs` source commit `aa145e8757c6982aab6a8336d3bba43d1a4c6fae`](https://github.com/KillingSpark/zstd-rs/tree/aa145e8757c6982aab6a8336d3bba43d1a4c6fae/ruzstd).
The upstream source, `LICENSE`, and README are retained here.

The local patch rejects decoded block output larger than the Zstandard block
maximum (`min(frame window, 128 KiB)`) before appending literals. Upstream 0.9.1
checks sequence output but misses literals-only blocks and trailing literals
in sequence blocks. The local patch also rejects the two reserved low bits in
the sequence compression modes and ordinary history repeat offsets larger than
the frame window, while retaining Zstandard's dictionary-backed long-offset
exception. Upstream 0.9.1 masks the reserved bits and validates repeat offsets
against the current buffer length, which may include literals already produced
in the same block. Dictionary-backed match continuations bypass the ordinary
history check after their source is validated against the initial dictionary
window. Raw and RLE appends update the decoder's output counter so dictionary
access expires after the initial window as it does for compressed-block output.
The local copy uses `README.md` and updates the manifest and
`include_str!` paths so case-sensitive hosts resolve the copied file.
