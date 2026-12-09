#!/usr/bin/env bash
# Gate: no .rs file under crates/ is over the 3,000-line cap (AGENTS.md).
# A file that was over the cap when the gate arrived stays pinned at its
# then-current length in scripts/file-size-allowlist.txt, one row per file
# as "path lines"; a pinned file fails when it grows past its pin. The
# list can only shrink. A row that is not a path and a number of digits,
# or a pin of more than 18 digits, fails the gate naming the row. Silent
# when it passes; names the file when not.
set -euo pipefail

CAP=3000
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
ALLOWLIST="$ROOT/scripts/file-size-allowlist.txt"
tmp="" # the selftest's throwaway tree; cleaned by the EXIT trap

# $1 allowlist file. Every non-blank row is a path and a pin of at most
# 18 digits, which always fits the 64-bit signed integer [ compares; a
# malformed row is named and fails the gate, whatever the files hold.
check_rows() {
    awk -v list="$1" '
        {
            n++
            if ($0 ~ /^[ \t]*$/) next
            if (NF != 2 || $2 !~ /^[0-9]+$/ || length($2) > 18) {
                printf "malformed row in %s, line %d: %s\n", list, n, $0
                bad = 1
            }
        }
        END { exit bad }
    ' "$1"
}

# $1 root whose crates/ is scanned, $2 allowlist file. A tree that
# cannot be scanned fails the gate with find's message.
run_gate() {
    local root="$1" allowlist="$2" file lines pin rel bad=0 listing
    if [ -f "$allowlist" ] && ! check_rows "$allowlist"; then
        return 1
    fi
    listing=$(mktemp) || return 1
    find "$root/crates" -type f -name '*.rs' -print0 > "$listing" || {
        rm -f "$listing"
        return 1
    }
    while IFS= read -r -d '' file; do
        lines=$(wc -l < "$file" | tr -d '[:space:]')
        [ "$lines" -gt "$CAP" ] || continue
        rel="${file#"$root"/}"
        pin=$(awk -v p="$rel" '$1 == p { print $2; exit }' "$allowlist")
        if [ -z "$pin" ]; then
            echo "$rel is $lines lines, over the $CAP-line cap"
            bad=1
        elif [ "$lines" -gt "$pin" ]; then
            echo "$rel is $lines lines, past its pin of $pin"
            bad=1
        fi
    done < "$listing"
    rm -f "$listing"
    return "$bad"
}

selftest() {
    local out st ok=0 allow
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
    mkdir -p "$tmp/crates/fake/src" "$tmp/scripts"
    allow="$tmp/scripts/file-size-allowlist.txt"
    : > "$allow"

    # A file of 3,000 lines passes in silence.
    seq 1 3000 > "$tmp/crates/fake/src/at_cap.rs"
    out=$(run_gate "$tmp" "$allow") && st=0 || st=$?
    if [ "$st" -ne 0 ] || [ -n "$out" ]; then
        echo "selftest case 1 failed: 3,000 lines should pass silently (exit $st)${out:+: $out}"
        ok=1
    fi

    # A file of 3,001 lines fails and names the file.
    seq 1 3001 > "$tmp/crates/fake/src/over.rs"
    out=$(run_gate "$tmp" "$allow") && st=0 || st=$?
    if [ "$st" -eq 0 ] || ! printf '%s' "$out" | grep -q 'crates/fake/src/over.rs'; then
        echo "selftest case 2 failed: 3,001 lines should fail naming the file (exit $st): $out"
        ok=1
    fi

    # A pinned file at its pinned length passes.
    rm "$tmp/crates/fake/src/over.rs"
    seq 1 3005 > "$tmp/crates/fake/src/pinned.rs"
    printf '%s\n' 'crates/fake/src/pinned.rs 3005' > "$allow"
    out=$(run_gate "$tmp" "$allow") && st=0 || st=$?
    if [ "$st" -ne 0 ] || [ -n "$out" ]; then
        echo "selftest case 3 failed: a pinned file at its length should pass silently (exit $st)${out:+: $out}"
        ok=1
    fi

    # The same file one line longer fails.
    seq 1 3006 > "$tmp/crates/fake/src/pinned.rs"
    out=$(run_gate "$tmp" "$allow") && st=0 || st=$?
    if [ "$st" -eq 0 ] || ! printf '%s' "$out" | grep -q 'crates/fake/src/pinned.rs'; then
        echo "selftest case 4 failed: a pinned file grown by a line should fail naming it (exit $st): $out"
        ok=1
    fi

    # A malformed row fails the gate naming the row, even when the file
    # it names is over the cap.
    rm "$tmp/crates/fake/src/pinned.rs"
    seq 1 3001 > "$tmp/crates/fake/src/over.rs"
    printf '%s\n' 'crates/fake/src/over.rs abc' > "$allow"
    out=$(run_gate "$tmp" "$allow") && st=0 || st=$?
    if [ "$st" -eq 0 ] || ! printf '%s' "$out" | grep -q 'crates/fake/src/over.rs abc'; then
        echo "selftest case 5 failed: a malformed row should fail the gate naming it (exit $st): $out"
        ok=1
    fi

    # A pin of digits too long for bash to compare is a malformed row.
    printf '%s\n' 'crates/fake/src/over.rs 99999999999999999999999' > "$allow"
    out=$(run_gate "$tmp" "$allow") && st=0 || st=$?
    if [ "$st" -eq 0 ] || ! printf '%s' "$out" | grep -q 'crates/fake/src/over.rs 99999999999999999999999'; then
        echo "selftest case 6 failed: an over-long pin should fail the gate naming it (exit $st): $out"
        ok=1
    fi

    # A folder that cannot be read fails the gate with find's message;
    # when the user can read the folder anyway, the case says so and
    # skips.
    : > "$allow"
    rm "$tmp/crates/fake/src/over.rs"
    mkdir -p "$tmp/crates/fake/hidden"
    seq 1 3001 > "$tmp/crates/fake/hidden/over.rs"
    chmod 000 "$tmp/crates/fake/hidden"
    if [ -r "$tmp/crates/fake/hidden" ]; then
        chmod 755 "$tmp/crates/fake/hidden"
        echo "selftest case 7 skipped: the user can read the folder anyway"
    else
        out=$(run_gate "$tmp" "$allow" 2>&1) && st=0 || st=$?
        chmod 755 "$tmp/crates/fake/hidden"
        if [ "$st" -eq 0 ] || ! printf '%s' "$out" | grep -q 'Permission denied'; then
            echo "selftest case 7 failed: an unreadable folder should fail the gate (exit $st): $out"
            ok=1
        fi
    fi

    return "$ok"
}

case "${1:-}" in
    --selftest) selftest ;;
    "") run_gate "$ROOT" "$ALLOWLIST" ;;
    *) echo "usage: $0 [--selftest]"; exit 2 ;;
esac
