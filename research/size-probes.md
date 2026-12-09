# Size probes: what each part costs in a stripped binary

**Date:** 2026-12-09
**Method:** built the probes under `research/probes/` in a scratch copy outside the tree, with `cargo build --release --workspace`, and measured the binaries on disk. Host: Apple M1, macOS 26.6.2, `rustc 1.100.0` stable, target `aarch64-apple-darwin`. Release profile from the workspace manifest: `opt-level = "z"`, `lto = "thin"`, `codegen-units = 1`, `strip = true`, `debug = false`, the same four flags as zerostack's manifest. Versions are pinned in `research/probes/Cargo.lock`. Sizes are bytes; MB means 1,000,000 bytes, the unit `adapt-analysis.md` uses. Packages are unique names in `cargo tree -p <probe> -e normal` (linked) and `-e normal,build` (compiled). Each probe was run once on its no-network path and printed its line.

Not measured: a Linux or musl build (no musl target or cross linker is installed here), RAM, startup time.

## State of the probes

The nine probes did not compile as written, and the tree held no `Cargo.lock` and no `target/`, so nothing showed they had ever been built. Fixed in the tree before measuring: `p-acp` and `p-all` named a trait (`Role`) where a type was needed; `p-rmcp` and `p-all` called `Tool::new` with two arguments where `rmcp` 3.12.1 takes three, and a `with_uri` constructor that does not exist (`from_uri` does); `p-all` needed the error type spelled out for `Sse::new`. Two probes were added: `p-light` (everything planned except MCP, SQLite and ACP) and `p-mcp-stdio` (`p-light` plus the MCP client over child processes only). `p-server` still warns about an unused `tokio-stream` and `p-light` about an unused `thiserror`; left as found.

## Results

| Probe | What it pulls in | Bytes | MB | Linked packages | Compiled packages |
|---|---|---:|---:|---:|---:|
| `p-floor` | serde, serde_json, clap, toml, anyhow, thiserror. No async runtime, no HTTP | 811,088 | 0.81 | 34 | 34 |
| `p-core` | `p-floor` plus tokio with a trimmed feature set | 1,013,120 | 1.01 | 43 | 43 |
| `p-ureq` | ureq 3.6 with rustls, JSON | 2,256,544 | 2.26 | 32 | 41 |
| `p-reqwest` | reqwest 0.13 with rustls and streaming, tokio, futures | 2,964,672 | 2.96 | 95 | 103 |
| `p-server` | axum 0.8 (http1, tokio, json), tokio multi-thread, futures | 1,006,848 | 1.01 | 49 | 49 |
| `p-sqlite` | rusqlite 0.43 with the bundled C amalgamation | 1,254,816 | 1.25 | 10 | 15 |
| `p-rmcp` | rmcp 3.12.1 client, child-process and streamable-HTTP transports. The HTTP transport brings reqwest | 4,689,696 | 4.69 | 108 | 109 |
| `p-acp` | agent-client-protocol 5.7, stdio | 324,448 | 0.32 | 71 | 73 |
| `p-light` | tokio, serde, clap, toml, anyhow, thiserror, ureq, axum, futures | 3,156,592 | 3.16 | 93 | 101 |
| `p-mcp-stdio` | `p-light` plus rmcp with `client` and `transport-child-process` only | 4,277,808 | 4.28 | 118 | 127 |
| `p-all` | all of the above together | 6,659,344 | 6.66 | 191 | 203 |

Reference points on the same machine class, from `research/adapt/`: zerostack 1.8.6 is 17,656,032 bytes (17.66 MB) and goose-acp 1.62.0 is 16,881,696 bytes (16.88 MB), both shipped macOS arm64 binaries.

## What the numbers say

- An async runtime is cheap: tokio adds 202,032 bytes and 9 packages to the floor.
- MCP over child processes adds 1,121,216 bytes and 25 packages to the light set, and needs no reqwest.
- MCP's streamable-HTTP transport is the expensive road. `p-all` is 2,381,536 bytes and 73 packages above `p-mcp-stdio`; that gap also holds SQLite and the ACP types, so it is an upper bound for the HTTP transport.
- The distance between the light set and everything is 3,502,752 bytes and 98 packages.
- A blocking HTTP client with TLS is 0.71 MB lighter than the async one when each stands alone (2.26 against 2.96 MB). The reqwest probe also carries tokio, so inside one binary that already has tokio the gap is smaller; not decomposed.
- SQLite is the only C code in the set, so a musl build of it needs a C cross-compiler.
- The newest Rust the pinned tree asks for is 1.89.0 (`uuid` 1.29.3, `rusqlite` 0.43.0).

## What the numbers do not say

Every probe only touches its crates, so each figure is a floor for that layer, not the cost of real use. omatik's own code comes on top of every floor, and how much is unknown until modules are built. `p-acp` barely uses its crate, so its 0.32 MB says nothing about ACP in practice; only its package count is meaningful. The 17.7 MB reference binaries are complete agents with far more code than any probe, so the gap to 6.66 MB is not room to spend.

## Implications for omatik (the agent's reading, not a ruling)

1. The lightness budget can start from measured floors: 3.16 MB without MCP, 6.66 MB with everything, on macOS arm64. Limits for the size gate are the owner's choice (`REQUIREMENTS.md`, open point 1); the basis moves to musl once that build exists.
2. The two builds in "one binary, or a light one plus a full one" (open point 3) are 3.5 MB and 98 packages apart. One tree with cargo features gives both, so the question is only which features the default build turns on.
3. MCP servers run as child processes in the common case. Taking child processes first and leaving the HTTP transport to an opt-in build keeps most of MCP's cost out of the default binary. For the `mcp` module spec.
4. A text event log before SQLite (open point 4) keeps the binary free of C, and may let the musl build go without a C cross-compiler (not tried). For the `store` module spec.
5. Startup time and RAM still need numbers, and can only be taken once `omatik run` exists. The `cli` module should carry the measuring step.
