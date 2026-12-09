# Static musl builds of the TLS-bearing probe, made with zig

**Date:** 2026-12-09
**Method:** installed zig 0.17.1 (Homebrew) and `cargo-zigbuild` 0.24.1 (`cargo install`), then built the probe `p-light` from `research/probes` (the light shape: `ureq` 3.6.0 with rustls, so `aws-lc-sys` 0.47.0 compiles its C) for both musl targets:

```
CARGO_TARGET_DIR=$(mktemp -d)/target cargo zigbuild --release --locked -p p-light --target x86_64-unknown-linux-musl
CARGO_TARGET_DIR=...              cargo zigbuild --release --locked -p p-light --target aarch64-unknown-linux-musl
```

The build directory was a fresh `mktemp -d` outside the tree, so `research/probes` stayed untouched (`--locked`; `git status` clean). The toolchain was rustc 1.100.0, taken from the tree's `rust-toolchain.toml`. To capture which builder `aws-lc-sys` chose, that one crate was rebuilt once per target with `-vv` and the build script's output read.

## Findings

- **Both builds succeeded**, with no CMake: the `cmake` program never ran and no `CMakeCache.txt` exists in the build tree.
- **`aws-lc-sys` 0.47.0 took the `cc`-crate way on both targets.** Its build script prints `Building with: CC`, and `CC_x86_64_unknown_linux_musl` / `CC_aarch64_unknown_linux_musl` were set to cargo-zigbuild's wrapper scripts (`zigcc-x86_64-unknown-linux-musl-…sh`, `zigcc-aarch64-unknown-linux-musl-…sh`), which hand the compilation to zig as the C compiler. The `cmake` crate remains in aws-lc-sys's build-dependency list but was not exercised.
- **The crate's ready-made bindings covered both targets.** Each build emitted `--cfg universal` (the pre-generated bindings path); the `bindgen` feature stayed off and no bindgen tool ran. No extra tooling was needed.
- **Build time** (first build per target, 8 jobs, warm cargo registry): x86_64 about 60 s, aarch64 about 62 s.
- **Binary sizes**, stripped release: x86_64 `p-light` 3,574,384 bytes (3.57 MB); aarch64 3,089,552 bytes (3.09 MB).
- **What `file` printed:**

```
p-light (x86_64-unknown-linux-musl):  ELF 64-bit LSB executable, x86-64, version 1 (SYSV), statically linked, stripped
p-light (aarch64-unknown-linux-musl): ELF 64-bit LSB executable, ARM aarch64, version 1 (SYSV), statically linked, stripped
```

- **Versions:** zig 0.17.1, cargo-zigbuild 0.24.1, rustc 1.100.0, macOS 25.6.0 arm64.

This answers the two "Not known" points of `research/tls-c-code.md`: `aws-lc-sys` compiles through the `cc` crate under zig for both musl targets, CMake is not needed, and the shipped bindings suffice. What is still not shown here: that the binaries run. That needs a Linux machine.

A note taken on the way: the probe's own build prints one warning (`cargo::unused_dependencies` about `thiserror` in `p-light`). It belongs to the probes workspace, which is a research record's fixture and is not edited.
