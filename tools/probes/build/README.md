# Linux synthetic package boundary

Run `python3 tools/probes/build/package_linux_smoke.py /path/to/new-package.tar` on Linux with Python 3, Rust 1.100.0, Cargo, and Clang available. The output path must not already exist; publication is atomic and never replaces an existing file. The smoke builds a fresh native generation with the authored C fixture, runs the build crate's manifest verifier, and packages only `artifact.manifest` plus the plain executable `probe`.

The archive is a deterministic USTAR stream with exactly two regular members in fixed order. The manifest is mode 0644, the executable is mode 0755, and both have zero uid, gid, and mtime with empty owner names. The tar contains no host paths or user metadata. Build and extraction staging live in a unique private temporary directory and are removed after success or failure.

Run the standalone verifier with `python3 tools/probes/build/verify_linux_package.py package.tar`. It validates the physical tar headers directly, including checksums, exact member names, modes, bounds, end markers, and the exact manifest SHA-256 and byte count. PAX/GNU metadata records, sparse members, links, special files, duplicate or extra entries, traversal paths, truncation, and oversized data are rejected. The verifier treats archive contents as bytes and never executes them; it does not extract the supplied archive.

The packaging smoke may execute only its own locally built fixture after validating the generated package and writing the already verified local bytes into a private fresh directory. That execution uses an empty environment apart from a system PATH and C locale. No real game, Steam profile, device, or user save data is involved.

Run the authored boundary tests with `python3 -B -m unittest tools.probes.build.test_linux_package`.
