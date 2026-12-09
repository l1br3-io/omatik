#!/usr/bin/env bash
# Gate: every local link in README.md and docs/*.md (when the directory
# exists) points at a file that exists, and its #anchor, when it has one,
# is a heading in that file. External links (http, https, mailto) are not
# checked. Silent when it passes; names the link when not.
# --selftest makes three links under a temporary directory: a good one,
# a missing file, a missing anchor. Silent when it passes.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
tmp="" # the selftest's throwaway tree; cleaned by the EXIT trap

# slug turns a heading's text into its anchor the way GitHub does:
# lowercase, letters/numbers/spaces/dashes kept, spaces to dashes.
slug() {
    printf '%s\n' "$1" \
        | tr '[:upper:]' '[:lower:]' \
        | tr -d '`*_/' \
        | sed -E 's/[^a-z0-9 -]//g; s/ /-/g'
}

headings() { # $1 file: print the slug of every markdown heading in it
    awk '/^#+ / {
        line = $0
        sub(/^#+ /, "", line)
        gsub(/^ +| +$/, "", line)
        print line
    }' "$1" | while IFS= read -r h; do slug "$h"; done
}

check_file() { # $1 markdown file
    local md="$1" link dest anchor target_path slug ok=0
    while IFS= read -r link; do
        case "$link" in
            http://* | https://* | mailto:*) continue ;;
        esac
        dest="${link%%#*}"
        anchor="${link#*#}"
        [ "$anchor" != "$link" ] || anchor=""
        if [ -z "$dest" ]; then
            target_path="$md"
        else
            target_path="$(cd "$(dirname "$md")" && pwd)/$dest"
        fi
        if [ ! -e "$target_path" ]; then
            echo "$md: link points at a missing file: $link"
            ok=1
            continue
        fi
        if [ -n "$anchor" ] && [ -f "$target_path" ]; then
            slug=$(headings "$target_path" | grep -Fx "$anchor" || true)
            if [ -z "$slug" ]; then
                echo "$md: link points at a missing anchor: $link"
                ok=1
            fi
        fi
    done < <(grep -oE '\]\(([^)]+)\)' "$md" | sed -E 's/^\]\((.*)\)$/\1/')
    return "$ok"
}

run_gate() { # $1 root
    local root="$1" md bad=0
    for md in "$root/README.md" "$root"/docs/*.md; do
        [ -e "$md" ] || continue
        check_file "$md" || bad=1
    done
    return "$bad"
}

selftest() {
    local ok=0 out st
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
    self="$tmp/check_docs_links.sh"
    cp "$(cd "$(dirname "$0")" && pwd)/$(basename "$0")" "$self"

    cat > "$tmp/README.md" <<'EOF'
# Fake readme

A [good link](page.md) and a [section](page.md#the-heading).
EOF
    printf '# Fake page\n\n## The Heading\n\ntext\n' > "$tmp/page.md"

    # The good links pass in silence.
    out=$("$self" --root "$tmp" 2>&1) && st=0 || st=$?
    if [ "$st" -ne 0 ] || [ -n "$out" ]; then
        echo "selftest case 1 failed: good links should pass silently (exit $st)${out:+: $out}"
        ok=1
    fi

    # A link to a missing file fails and names the link.
    printf '# Fake readme\n\nA [dangling file](absent.md).\n' > "$tmp/README.md"
    out=$("$self" --root "$tmp" 2>&1) && st=0 || st=$?
    if [ "$st" -eq 0 ] || ! printf '%s' "$out" | grep -q 'absent.md'; then
        echo "selftest case 2 failed: a missing file should fail naming the link (exit $st): $out"
        ok=1
    fi

    # A link to a missing anchor fails and names the link.
    printf '# Fake readme\n\nA [dangling anchor](page.md#no-such-heading).\n' > "$tmp/README.md"
    out=$("$self" --root "$tmp" 2>&1) && st=0 || st=$?
    if [ "$st" -eq 0 ] || ! printf '%s' "$out" | grep -q 'no-such-heading'; then
        echo "selftest case 3 failed: a missing anchor should fail naming the link (exit $st): $out"
        ok=1
    fi

    return "$ok"
}

case "${1:-}" in
    --selftest) selftest ;;
    --root) shift; run_gate "$1" ;;
    "") run_gate "$ROOT" ;;
    *) echo "usage: $0 [--selftest|--root <dir>]" >&2; exit 2 ;;
esac
