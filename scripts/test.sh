#!/usr/bin/env bash
# test: the tests of what a change touched, and nothing wider (owner
# ruling, 2026-12-06). The path table:
#   nothing                        cargo test --workspace, then --all-features,
#                                  then -p omatik --no-default-features
#   crates/<c>/src/lib.rs|main.rs  cargo test -p <c>
#   crates/<c>/src/a/b.rs          cargo test -p <c> --lib a::b
#   crates/<c>/src/a.rs            cargo test -p <c> --lib a
#   crates/<c>/src/a[/b]  (dir)   cargo test -p <c> --lib a[::b]
#   crates/<c>/tests/<stem>.rs     cargo test -p <c> --test <stem>
#   crates/<c>[, crates/<c>/src]   cargo test -p <c>
#   a plain word                   cargo test --workspace <word>
# A path that does not exist, or is not a Rust file under crates/, is an
# error naming it. With no argument the self-tests run first.
# --dry-run prints the commands; --selftest checks every row. Silent.
set -euo pipefail

tmp="" # the selftest's throwaway tree; cleaned by the EXIT trap

# one fills CMD with the argv of the single cargo command the given
# arguments select. A plain word is one argument, whatever it holds.
# Errors print to stderr and return 1, naming the path. With no argument
# the first of the three workspace commands is selected.
one() {
    CMD=()
    if [ "$#" -eq 0 ] || [ -z "${1:-}" ]; then
        CMD=(cargo test --workspace)
        return 0
    fi
    local path="$1"
    case "$path" in
        # A plain word (no slash) is a test-name filter.
        */*) ;;
        *) CMD=(cargo test --workspace "$path"); return 0 ;;
    esac
    if [ ! -e "$path" ]; then
        echo "test: no such path: $path" >&2
        return 1
    fi
    case "$path" in
        crates/* | */crates/*) ;;
        *) echo "test: not a path under crates/: $path" >&2; return 1 ;;
    esac
    local rest="${path#*crates/}"
    local crate="${rest%%/*}"
    local after="${rest#"$crate"}"
    after="${after#/}"
    if [ -z "$after" ]; then
        CMD=(cargo test -p "$crate")
        return 0
    fi
    if [ -f "$path" ]; then
        case "$path" in
            *.rs) ;;
            *) echo "test: not a Rust file under crates/: $path" >&2; return 1 ;;
        esac
        case "$after" in
            src/lib.rs | src/main.rs)
                CMD=(cargo test -p "$crate")
                ;;
            tests/*.rs)
                local stem="${after#tests/}"
                CMD=(cargo test -p "$crate" --test "${stem%.rs}")
                ;;
            src/*.rs | src/*/*.rs)
                local mod="${after#src/}"
                mod="${mod%.rs}"
                CMD=(cargo test -p "$crate" --lib "${mod//\//::}")
                ;;
            *)
                echo "test: no test rule for path: $path" >&2
                return 1
                ;;
        esac
        return 0
    fi
    # A directory.
    case "$after" in
        src)
            CMD=(cargo test -p "$crate")
            ;;
        src/*)
            local mod="${after#src/}"
            CMD=(cargo test -p "$crate" --lib "${mod//\//::}")
            ;;
        *)
            echo "test: no test rule for path: $path" >&2
            return 1
            ;;
    esac
}

# plan prints the commands the given arguments select, one per line, the
# same text as ever. With no argument it prints the three workspace
# commands: the whole workspace, then with --all-features, then the light
# build of `omatik`, which has no default feature and so no MCP.
plan() {
    if [ "$#" -eq 0 ] || [ -z "${1:-}" ]; then
        printf 'cargo test --workspace\ncargo test --workspace --all-features\ncargo test -p omatik --no-default-features\n'
        return 0
    fi
    one "$@" || return 1
    printf '%s\n' "${CMD[*]}"
}

run() {
    local st=0
        if [ "$#" -eq 0 ] || [ -z "${1:-}" ]; then
            CMD=(cargo test --workspace)
            "${CMD[@]}" || { st=$?; return "$st"; }
        CMD=(cargo test --workspace --all-features)
        "${CMD[@]}" || st=$?
        # The light build is in neither command above.
        CMD=(cargo test -p omatik --no-default-features)
        "${CMD[@]}" || st=$?
        return "$st"
    fi
    one "$@" || return 1
    "${CMD[@]}" || st=$?
    return "$st"
}

selftest() {
    local ok=0 out st expected
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
    mkdir -p "$tmp/crates/fake/src/a" "$tmp/crates/fake/tests"
    self="$tmp/test.sh"
    cp "$(cd "$(dirname "$0")" && pwd)/$(basename "$0")" "$self"

    check() { # $1 case name, $2 expected, $3 actual, $4 exit code, $5 want exit
        if [ "$3" != "$2" ] || [ "$4" -ne "$5" ]; then
            echo "selftest $1 failed: exit $4 (want $5), got '${3:-<empty>}' (want '$2')"
            ok=1
        fi
    }

    out=$("$self" --dry-run 2>&1) && st=0 || st=$?
    check no-arg 'cargo test --workspace
cargo test --workspace --all-features
cargo test -p omatik --no-default-features' "$out" "$st" 0

    : > "$tmp/crates/fake/src/lib.rs"
    out=$("$self" --dry-run "$tmp/crates/fake/src/lib.rs" 2>&1) && st=0 || st=$?
    check lib "cargo test -p fake" "$out" "$st" 0

    : > "$tmp/crates/fake/src/main.rs"
    out=$("$self" --dry-run "$tmp/crates/fake/src/main.rs" 2>&1) && st=0 || st=$?
    check main "cargo test -p fake" "$out" "$st" 0

    : > "$tmp/crates/fake/src/a/b.rs"
    out=$("$self" --dry-run "$tmp/crates/fake/src/a/b.rs" 2>&1) && st=0 || st=$?
    check nested "cargo test -p fake --lib a::b" "$out" "$st" 0

    out=$("$self" --dry-run "$tmp/crates/fake/src/a" 2>&1) && st=0 || st=$?
    check src-dir "cargo test -p fake --lib a" "$out" "$st" 0

    : > "$tmp/crates/fake/tests/run.rs"
    out=$("$self" --dry-run "$tmp/crates/fake/tests/run.rs" 2>&1) && st=0 || st=$?
    check tests-file "cargo test -p fake --test run" "$out" "$st" 0

    out=$("$self" --dry-run "$tmp/crates/fake" 2>&1) && st=0 || st=$?
    check crate-dir "cargo test -p fake" "$out" "$st" 0

    out=$("$self" --dry-run "$tmp/crates/fake/src" 2>&1) && st=0 || st=$?
    check src-itself "cargo test -p fake" "$out" "$st" 0

    out=$("$self" --dry-run shell 2>&1) && st=0 || st=$?
    check plain-word "cargo test --workspace shell" "$out" "$st" 0

    # A plain word reaches cargo as one argument whatever it holds: a
    # stand-in cargo prints its arguments, and nothing inside the word
    # is evaluated.
    mkdir -p "$tmp/bin"
    cat > "$tmp/bin/cargo" <<'EOF'
#!/bin/sh
printf '%s\n' "$@"
EOF
    chmod +x "$tmp/bin/cargo"
    out=$(cd "$tmp" && PATH="$tmp/bin:$PATH" "$self" 'two words' 2>&1) && st=0 || st=$?
    check plain-word-space 'test
--workspace
two words' "$out" "$st" 0
    out=$(cd "$tmp" && PATH="$tmp/bin:$PATH" "$self" 'zzz; touch POC-TEST' 2>&1) && st=0 || st=$?
    check plain-word-semicolon 'test
--workspace
zzz; touch POC-TEST' "$out" "$st" 0
    if [ -e "$tmp/POC-TEST" ]; then
        echo "selftest plain-word-semicolon failed: the word was evaluated, POC-TEST was created"
        ok=1
    fi

    # A failing command fails the run, and the real cargo never runs:
    # the stand-in cargo succeeds for the first two commands of the
    # plan and fails the third, and `run` ends with the third command's
    # status. `run` is called here itself, in a subshell: the script
    # with no argument would run the selftest again, and this case is
    # in it.
    mkdir -p "$tmp/bin-fail"
    cat > "$tmp/bin-fail/cargo" <<'EOF'
#!/bin/sh
count=$(cat "$COUNT_FILE" 2>/dev/null || echo 0)
count=$((count + 1))
echo "$count" > "$COUNT_FILE"
[ "$count" -ge 3 ] && exit 101
exit 0
EOF
    chmod +x "$tmp/bin-fail/cargo"
    : > "$tmp/count"
    st=0
    out=$(COUNT_FILE="$tmp/count" PATH="$tmp/bin-fail:$PATH" run 2>&1) || st=$?
    check third-command-fails '' "$out" "$st" 101

    # The first command's early return fails the run too, and the real
    # cargo never runs: this stand-in fails the first call, and `run`
    # ends with its status, without reaching the second command.
    mkdir -p "$tmp/bin-fail-first"
    cat > "$tmp/bin-fail-first/cargo" <<'EOF'
#!/bin/sh
count=$(cat "$COUNT_FILE" 2>/dev/null || echo 0)
count=$((count + 1))
echo "$count" > "$COUNT_FILE"
[ "$count" -ge 1 ] && exit 101
exit 0
EOF
    chmod +x "$tmp/bin-fail-first/cargo"
    : > "$tmp/count"
    st=0
    out=$(COUNT_FILE="$tmp/count" PATH="$tmp/bin-fail-first:$PATH" run 2>&1) || st=$?
    check first-command-fails '' "$out" "$st" 101

    out=$("$self" --dry-run "$tmp/crates/nope.rs" 2>&1) && st=0 || st=$?
    check missing "test: no such path: $tmp/crates/nope.rs" "$out" "$st" 1

    : > "$tmp/crates/fake/notes.md"
    out=$("$self" --dry-run "$tmp/crates/fake/notes.md" 2>&1) && st=0 || st=$?
    check not-rust "test: not a Rust file under crates/: $tmp/crates/fake/notes.md" "$out" "$st" 1

    return "$ok"
}

case "${1:-}" in
    --dry-run) shift; plan "$@" ;;
    --selftest) selftest ;;
    "")
        selftest
        run
        ;;
    *) run "$@" ;;
esac
