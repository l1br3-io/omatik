#!/usr/bin/env bash
# fmt: rustfmt (edition 2024) on what the path names. A .rs file formats
# that file; a directory formats every .rs under it, recursively; no path
# runs `cargo fmt --all`. A missing path, a non-.rs file, a directory
# without .rs files, or a folder that cannot be read is an error naming
# it: the recipe never does nothing in silence. --dry-run prints the
# command instead of running it.
# --selftest checks the path table. Silent when it passes.
set -euo pipefail

EDITION=2024
tmp="" # the selftest's throwaway tree; cleaned by the EXIT trap

# resolve checks the arguments and fills FILES with one path per
# element, safe for any file name: no path leaves FILES empty (cargo
# fmt --all), a .rs file leaves the one file, a directory leaves every
# .rs under it, recursively. Returns 1 with a message on stderr when
# the arguments are not usable.
resolve() {
    FILES=()
    local path
    if [ "$#" -eq 0 ]; then
        return 0
    fi
    path="$1"
    if [ ! -e "$path" ]; then
        echo "fmt: no such path: $path" >&2
        return 1
    fi
    if [ -f "$path" ]; then
        case "$path" in
            *.rs) FILES+=("$path") ;;
            *) echo "fmt: not a .rs file: $path" >&2; return 1 ;;
        esac
        return 0
    fi
    local f listing
    listing=$(mktemp) || return 1
    find "$path" -type f -name '*.rs' -print0 > "$listing" || {
        rm -f "$listing"
        echo "fmt: cannot list the files under $path" >&2
        return 1
    }
    sort -z -o "$listing" "$listing" || {
        rm -f "$listing"
        return 1
    }
    while IFS= read -r -d '' f; do
        FILES+=("$f")
    done < "$listing"
    rm -f "$listing"
    if [ "${#FILES[@]}" -eq 0 ]; then
        echo "fmt: no .rs files under $path" >&2
        return 1
    fi
}

# plan prints the command the given arguments select, one line, and
# returns 1 with a message on stderr when the arguments are not usable.
plan() {
    resolve "$@" || return 1
    if [ "${#FILES[@]}" -eq 0 ]; then
        echo "cargo fmt --all"
    else
        echo "rustfmt --edition $EDITION ${FILES[*]}"
    fi
}

run() {
    resolve "$@" || return 1
    if [ "${#FILES[@]}" -eq 0 ]; then
        cargo fmt --all
        return
    fi
    rustfmt --edition "$EDITION" "${FILES[@]}"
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

    # A directory whose .rs names hold a space and shell syntax reaches
    # rustfmt as file names: a stand-in rustfmt prints its arguments,
    # and nothing inside a name is evaluated.
    mkdir -p "$tmp/inject/src" "$tmp/bin"
    : > "$tmp/inject/src/a b.rs"
    : > "$tmp/inject/src/c\$(touch POC-FMT).rs"
    cat > "$tmp/bin/rustfmt" <<'EOF'
#!/bin/sh
printf '%s\n' "$@"
EOF
    chmod +x "$tmp/bin/rustfmt"
    expected="--edition
2024
$tmp/inject/src/a b.rs
$tmp/inject/src/c\$(touch POC-FMT).rs"
    out=$(cd "$tmp" && PATH="$tmp/bin:$PATH" "$self" "$tmp/inject/src" 2>&1) && st=0 || st=$?
    check inject-dir "$expected" "$out" "$st" 0
    if [ -e "$tmp/POC-FMT" ]; then
        echo "selftest inject-dir failed: the file name was evaluated, POC-FMT was created"
        ok=1
    fi

    # A folder that cannot be read fails the run with find's message;
    # when the user can read the folder anyway, the case says so and
    # skips.
    mkdir -p "$tmp/partial/src/hidden"
    : > "$tmp/partial/src/ok.rs"
    : > "$tmp/partial/src/hidden/inner.rs"
    chmod 000 "$tmp/partial/src/hidden"
    if [ -r "$tmp/partial/src/hidden" ]; then
        chmod 755 "$tmp/partial/src/hidden"
        echo "selftest partial-dir skipped: the user can read the folder anyway"
    else
        out=$(cd "$tmp" && PATH="$tmp/bin:$PATH" "$self" "$tmp/partial/src" 2>&1) && st=0 || st=$?
        chmod 755 "$tmp/partial/src/hidden"
        if [ "$st" -eq 0 ] || ! printf '%s' "$out" | grep -q 'fmt: cannot list'; then
            echo "selftest partial-dir failed: an unreadable folder should fail the run (exit $st): $out"
            ok=1
        fi
    fi

    return "$ok"
}

case "${1:-}" in
    --dry-run) shift; plan "$@" ;;
    --selftest) selftest ;;
    "") run ;;
    *) run "$@" ;;
esac
