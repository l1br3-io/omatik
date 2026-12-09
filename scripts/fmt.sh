#!/usr/bin/env bash
# fmt: rustfmt (edition 2024) on what the path names. A .rs file formats
# that file; a directory formats every .rs under it, recursively; no path
# runs `cargo fmt --all`. A missing path, a non-.rs file, or a directory
# without .rs files is an error naming it: the recipe never does nothing
# in silence. --dry-run prints the command instead of running it.
# --selftest checks the path table. Silent when it passes.
set -euo pipefail

EDITION=2024
tmp="" # the selftest's throwaway tree; cleaned by the EXIT trap

# plan prints the command the given arguments select, one line, and
# returns 1 with a message on stderr when the arguments are not usable.
plan() {
    local path
    if [ "$#" -eq 0 ]; then
        echo "cargo fmt --all"
        return 0
    fi
    path="$1"
    if [ ! -e "$path" ]; then
        echo "fmt: no such path: $path" >&2
        return 1
    fi
    if [ -f "$path" ]; then
        case "$path" in
            *.rs) echo "rustfmt --edition $EDITION $path" ;;
            *) echo "fmt: not a .rs file: $path" >&2; return 1 ;;
        esac
        return 0
    fi
    local files
    files=$(find "$path" -type f -name '*.rs' | sort)
    if [ -z "$files" ]; then
        echo "fmt: no .rs files under $path" >&2
        return 1
    fi
    echo "rustfmt --edition $EDITION $(printf '%s\n' "$files" | tr '\n' ' ' | sed 's/ $//')"
}

run() {
    local cmd
    cmd=$(plan "$@") || return 1
    eval "$cmd"
}

selftest() {
    local ok=0 out st expected
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
    mkdir -p "$tmp/crates/fake/src/deep" "$tmp/crates/fake/empty"
    self="$tmp/fmt.sh"
    cp "$(cd "$(dirname "$0")" && pwd)/$(basename "$0")" "$self"

    check() { # $1 case name, $2 expected, $3 actual, $4 exit code, $5 want exit
        if [ "$3" != "$2" ] || [ "$4" -ne "$5" ]; then
            echo "selftest $1 failed: exit $4 (want $5), got '${3:-<empty>}' (want '$2')"
            ok=1
        fi
    }

    # No path: cargo fmt --all.
    out=$("$self" --dry-run 2>&1) && st=0 || st=$?
    check no-path "cargo fmt --all" "$out" "$st" 0

    # A .rs file: rustfmt on that file.
    : > "$tmp/crates/fake/src/lib.rs"
    out=$("$self" --dry-run "$tmp/crates/fake/src/lib.rs" 2>&1) && st=0 || st=$?
    check rs-file "rustfmt --edition $EDITION $tmp/crates/fake/src/lib.rs" "$out" "$st" 0

    # A directory: every .rs under it, recursively.
    : > "$tmp/crates/fake/src/deep/inner.rs"
    out=$("$self" --dry-run "$tmp/crates/fake/src" 2>&1) && st=0 || st=$?
    check rs-dir "rustfmt --edition $EDITION $tmp/crates/fake/src/deep/inner.rs $tmp/crates/fake/src/lib.rs" "$out" "$st" 0

    # A directory without .rs files is an error naming it.
    out=$("$self" --dry-run "$tmp/crates/fake/empty" 2>&1) && st=0 || st=$?
    check empty-dir "fmt: no .rs files under $tmp/crates/fake/empty" "$out" "$st" 1

    # A missing path is an error naming it.
    out=$("$self" --dry-run "$tmp/crates/fake/src/nope.rs" 2>&1) && st=0 || st=$?
    check missing "fmt: no such path: $tmp/crates/fake/src/nope.rs" "$out" "$st" 1

    # A file that is not .rs is an error naming it.
    : > "$tmp/README.md"
    out=$("$self" --dry-run "$tmp/README.md" 2>&1) && st=0 || st=$?
    check not-rs "fmt: not a .rs file: $tmp/README.md" "$out" "$st" 1

    return "$ok"
}

case "${1:-}" in
    --dry-run) shift; plan "$@" ;;
    --selftest) selftest ;;
    "") run ;;
    *) run "$@" ;;
esac
