# Adaptable Projects: Shipped-Binary + Source Analysis (REA)

**Date:** 2026-12-09. Method: REA inspectors on official release binaries (`inspect_rust_binary`, `inspect_go_binary`), plus shallow source clones for Rust workspace layouts. Artifacts under `research/adapt/` (downloads + clones, untrusted scratch).

## Binary sizes (macOS arm64, on disk)

| Binary | Size | Note |
|---|---|---|
| codex 0.175.0 | 280 MB | exceeds REA's 256 MiB input cap — not inspectable; survey attributes size to embedded rusty_v8/OpenSSL/WebRTC |
| goose 1.62.0 | 183 MB | full CLI incl. local inference |
| crush 0.105.0 (Go) | 107 MB | full TUI + provider SDKs + telemetry |
| pi 0.9.0 | 61 MB | zero-unsafe Rust port |
| **zerostack 1.8.6** | **17.7 MB** | full coding agent: MCP, ACP, LSP, skills, permissions |
| **goose-acp 1.62.0** | **16.9 MB** | goose agent + ACP protocol, no CLI/local-inference |

None of the Rust binaries ship cargo-auditable `.dep-v0` metadata (REA confirmed absence on goose, goose-acp, zerostack, pi) — Rust dep lists had to come from source clones.

## What the Go binary disclosed (crush, embedded build info)

Full module list from the binary itself (Go embeds `go build -mod` records): the provider/agent layer is delegated to **`charm.land/fantasy` v0.48.3** (Charm's LLM framework) with **`charm.land/catwalk`** as model catalog; **`modelcontextprotocol/go-sdk`** for MCP; **`modernc.org/sqlite`** (pure-Go, zero CGO) for storage; **`go-git`** for snapshots; **`mvdan.cc/sh`** embedded POSIX shell for config/hooks; TUI stack (bubbletea v2, lipgloss, glamour, chroma, goldmark); cloud SDKs (anthropic-sdk-go, openai-go, google genai, aws-sdk-go-v2); telemetry: **posthog-go + machineid + OpenTelemetry**. Lesson: crush's weight = TUI + rendering + git + cloud SDKs + telemetry; and framework delegation (`fantasy`) is viable but hands over the agent loop.

## Goose workspace (source clone, 15 crates)

`goose` (core), `goose-cli`, `goose-mcp`, `goose-acp-types`, `goose-acp-macros`, `goose-roaming`, `goose-test`(+`-support`), and the `oi-kit-*` embeddable family: `oi-kit-agent`, `oi-kit-providers`, `oi-kit-provider-types`, `oi-kit-context-management`, `oi-kit-local-inference`, `oi-kit-download-manager`, `oi-kit-bindings`. The 183 MB vs 16.9 MB spread is dominated by `oi-kit-local-inference` + CLI extras: local inference is the single biggest weight driver in a Rust agent.

## Zerostack manifest (the lightness blueprint)

17.7 MB total with: `rig` 0.47 (agent framework), official `rmcp` 3.12 client **optional** (feature-gated: `client` + child-process + streamable-http transports), `agent-client-protocol` 5.6 **optional**, `lsp-types` **optional**, `reqwest` 0.13, `tokio` with trimmed feature set (no `full`), `crossterm` (plain terminal, not ratatui), `mimalloc`, `pulldown-cmark`, `ignore`, `toml`, `clap`. Modules: `agent/ engine/ session/ permission/ context/ provider.rs event.rs print.rs ui/ sandbox.rs` — nearly the omatic-core shape. Proof that commodity crates + feature gating deliver a full-featured agent at ~17 MB.

## Implications for Omatic crate layout

1. Two reference sizes bracket us: agent-core + protocol ≈ **17 MB** (goose-acp, zerostack); local inference is what explodes to 183 MB — never in core.
2. Feature-gated optional deps work in practice (zerostack ships MCP/ACP/LSP as `optional = true`).
3. Delegate-provider decision: `rig` (zerostack) and `fantasy` (crush) exist; Omatic's core loop is the product — write the loop, wrap a thin OpenAI-compat client; consider `rmcp` and `agent-client-protocol` crates for the protocol layers (official, feature-trimmable).
4. Size gates should compare against these anchors in CI.
