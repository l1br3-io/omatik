# omatik's own recipes. Silent when they pass; what failed is named when not.
set quiet

# List the recipes.
default:
    @just --list

# Run every script under scripts/ that has a --selftest mode, as the
# first step of `just check`. Silent when all pass; a failing script's
# output is printed with the failure.
selftest:
    #!/usr/bin/env bash
    set -euo pipefail
    status=0
    for script in scripts/*.sh; do
        [ -f "$script" ] || continue
        grep -q -- '--selftest' "$script" || continue
        if ! out=$("$script" --selftest 2>&1); then
            printf '%s\n' "$out"
            echo "selftest failed: $script"
            status=1
        fi
    done
    exit "$status"

# No .rs file under crates/ is over 3,000 lines (AGENTS.md).
size-check:
    @scripts/check_file_size.sh

# rustfmt on what the path names: a .rs file, or every .rs under a
# directory. With no path: cargo fmt --all.
fmt path='':
    @scripts/fmt.sh "{{path}}"

# Every file formatted?
fmt-check:
    @cargo fmt --check --all

# cargo clippy on the default build and again with --all-features. One
# warning fails the run and is named.
clippy:
    @cargo clippy -q --all-targets --workspace --locked -- -D warnings
    @cargo clippy -q --all-targets --workspace --locked --all-features -- -D warnings

# The tests of what a change touched, and nothing wider (owner ruling,
# 2026-12-06). With no path: the whole workspace, then --all-features,
# then the light build of `omatik` with no default features, and the
# scripts' self-tests.
test path='':
    @scripts/test.sh "{{path}}"

# Every local link in README.md and every page under docs/ resolves?
docs-check:
    @scripts/check_docs_links.sh

# Build one shape and print bytes and packages beside the caps. A slow
# release build, so it is not part of `just check`.
binary-size shape='default':
    @scripts/check_binary_size.sh {{shape}}

# The full gate: the scripts' self-tests, then fmt-check, clippy, test,
# size-check, docs-check, in that order, stopping at the first that
# fails. Silent when all pass.
check:
    #!/usr/bin/env bash
    set -euo pipefail
    quietly() {
        local out st
        out=$("$@" 2>&1) && st=0 || st=$?
        if [ "$st" -ne 0 ]; then
            printf '%s\n' "$out"
            exit "$st"
        fi
    }
    quietly just selftest
    quietly just fmt-check
    quietly just clippy
    quietly just test
    quietly just size-check
    quietly just docs-check

# The two static Linux binaries, built with cargo-zigbuild and zig.
# Fails when a build fails or a binary is missing or not statically
# linked. That the binaries run is not shown here: no walk is made
# (question 13, the owner's answer of 2026-12-09).
build-linux:
    #!/usr/bin/env bash
    set -euo pipefail
    for target in x86_64-unknown-linux-musl aarch64-unknown-linux-musl; do
        cargo zigbuild -q --release --locked -p omatik --target "$target"
    done
    for target in x86_64-unknown-linux-musl aarch64-unknown-linux-musl; do
        bin="target/$target/release/omatik"
        if [ ! -e "$bin" ]; then
            echo "build-linux: no binary at $bin"
            exit 1
        fi
        if ! file "$bin" | grep -q 'statically linked'; then
            echo "build-linux: $bin is not statically linked: $(file "$bin")"
            exit 1
        fi
    done
