# TLS brings C code into every build

**Date:** 2026-12-09
**Method:** read the dependency tree of the probes (`cargo tree -p <probe> -e normal,build`, lockfile `research/probes/Cargo.lock`), the unpacked crate sources in this machine's cargo registry (`~/.cargo/registry/src/`), and the crates.io API for one crate's version history. Nothing was built for musl and no size was measured here.

## Finding

`ureq` 3.6.0 gets TLS through its `rustls` feature, which turns on `rustls` 0.23.48 with the crypto provider `aws-lc-rs` 1.19.0 (ureq feature `_aws-lc-rs`). `aws-lc-rs` is Rust, but it links `aws-lc-sys` 0.47.0, and that crate compiles AWS-LC, a C library. The unpacked crate ships its sources: 426 `.c` files, 188 `.cc` files and 953 `.S` assembly files (counted over the whole crate, tests included), plus a `CMakeLists.txt`. Its build script (`builder/main.rs`) has two ways to compile them: through the `cc` crate (`builder/cc_builder.rs`) or through the `cmake` crate (`builder/cmake_builder.rs`; `cmake` is a build dependency of `aws-lc-sys`). Which files a given target compiles was not examined. `aws-lc-rs` and `aws-lc-sys` are in the trees of `p-ureq` and `p-light`, so every probe with HTTPS contains C code.

A scan of the 128 packages in the default-build tree (`p-mcp-stdio`) found C code only there. Two other crates hold small `.c` files that do not look like code linked into the binary (judged by path and name, not read): `cc` keeps two short probe sources under `src/`, and `nix` keeps one test file.

## What this corrects

`size-probes.md` (same day, written earlier) says "SQLite is the only C code in the set, so a musl build of it needs a C cross-compiler". Its implication 4 says a text event log "keeps the binary free of C, and may let the musl build go without a C cross-compiler". Both are wrong. A static Linux build needs a C toolchain for TLS whatever the store is. What a text store still gives: no second C library, a file a person can read, and the same bytes as the event stream. This record stands beside the earlier one, which is left as written.

## Not known

- Which of the two ways `aws-lc-sys` takes for `x86_64-unknown-linux-musl` and `aarch64-unknown-linux-musl` when built on this Mac, and whether it needs CMake there. `cmake` is installed on this machine; zig and `cargo-zigbuild` are not. Found out at the first build.
- Whether the crate's ready-made bindings cover those targets, or more tooling is needed to generate them (its `bindgen` feature is the fallback).

## A pure-Rust way out exists, as a pre-release

`rustls-rustcrypto` is a crypto provider for rustls written in Rust only. On crates.io its newest version is `0.1.0-pre.0` (published 2026-11-09); the one before is `0.0.2-alpha` from 2024-04-24. `ureq` 3.6.0 has a `rustls-no-provider` feature for a caller that installs its own provider. Not tried here: not built, not measured for size or speed.

## Implication (the agent's reading, not a ruling)

Requirement 1 says "pure-Rust". omatik's own code can be, and in the default-build tree every other package is. The goal text and the requirement should say which they mean: Rust with one audited C library for TLS, or a pre-release provider and no C at all. Decided in the `provider-openai` spec (proposal P18 in `SPEC.md`).
