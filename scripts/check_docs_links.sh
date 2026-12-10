#!/usr/bin/env bash
# Gate: every local link in README.md and docs/*.md (when the directory
# exists) points at a file that exists, and its #anchor, when it has one,
# is a heading in that file. Every page under docs/ is also linked from
# README's Documentation index: the lines under the heading whose text
# is Documentation, up to the next heading of the same or a higher
# level; a link counts when it points at the page, with or without an
# anchor, and a link from another part of README.md does not. External
# links (http, https, mailto) are not checked. Silent when it passes;
# names the link when not.
# --selftest makes four cases under a temporary directory: good links
# from the index, a missing file, a missing anchor, a page linked only
# from above the Documentation heading. Silent when it passes.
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

# index_links prints the link destinations in README's Documentation
# index: the lines under the heading whose text is Documentation, up to
# the next heading of the same or a higher level.
index_links() { # $1 README path
    awk '
        /^#+ / {
            line = $0
            level = 0
            while (substr(line, level + 1, 1) == "#") level++
            sub(/^#+ */, "", line)
            gsub(/^ +| +$/, "", line)
            if (in_doc && level <= doc_level) exit
            if (!in_doc && line == "Documentation") { in_doc = 1; doc_level = level; next }
        }
        in_doc { print }
    ' "$1" | grep -oE '\]\(([^)]+)\)' | sed -E 's/^\]\((.*)\)$/\1/'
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

# check_index: every page under docs/ (when the directory exists) is
# linked from README's Documentation index. A link counts when the path
# it points at is that page, with or without an anchor; a link from
# another part of README.md does not. A missing page is one line that
# names it.
check_index() { # $1 root
    local root="$1" page dest link linked bad=0
    [ -d "$root/docs" ] || return 0
    [ -f "$root/README.md" ] || return 0
    for page in "$root"/docs/*.md; do
        [ -e "$page" ] || continue
        dest="${page#"$root"/}"
        linked=0
        while IFS= read -r link; do
            [ -n "$link" ] || continue
            case "$link" in
                http://* | https://* | mailto:*) continue ;;
            esac
            if [ "${link%%#*}" = "$dest" ]; then
                linked=1
                break
            fi
        done < <(index_links "$root/README.md")
        if [ "$linked" -eq 0 ]; then
            echo "README.md: $dest is missing from the Documentation index"
            bad=1
        fi
    done
    return "$bad"
}

run_gate() { # $1 root
    local root="$1" md bad=0
    for md in "$root/README.md" "$root"/docs/*.md; do
        [ -e "$md" ] || continue
        check_file "$md" || bad=1
    done
    check_index "$root" || bad=1
    return "$bad"
}

selftest() {
    local ok=0 out st
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
    self="$tmp/check_docs_links.sh"
    cp "$(cd "$(dirname "$0")" && pwd)/$(basename "$0")" "$self"

    mkdir -p "$tmp/docs"
    printf '# Fake page\n\n## The Heading\n\ntext\n' > "$tmp/docs/page.md"
    printf '# Fake page\n\n## The Heading\n\ntext\n' > "$tmp/page.md"

    # The good links pass in silence: a page under docs/ linked from
    # README's Documentation index, with and without an anchor.
    cat > "$tmp/README.md" <<'EOF'
# Fake readme

## Documentation

- A [good link](docs/page.md) and a [section](docs/page.md#the-heading).
EOF
    out=$("$self" --root "$tmp" 2>&1) && st=0 || st=$?
    if [ "$st" -ne 0 ] || [ -n "$out" ]; then
        echo "selftest case 1 failed: good links should pass silently (exit $st)${out:+: $out}"
        ok=1
    fi

    # The trees of cases 2 and 3 stand alone: no docs/ directory, so
    # the Documentation index has nothing to say about them.
    rm -rf "$tmp/docs"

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

    # A page under docs/ linked only from above the Documentation
    # heading is missing from the index: the gate fails and names the
    # page. A link from the prose does not count.
    mkdir -p "$tmp/docs"
    printf '# Fake page\n\n## The Heading\n\ntext\n' > "$tmp/docs/page.md"
    cat > "$tmp/README.md" <<'EOF'
# Fake readme

A [link](docs/page.md) from the prose, above the index.

## Documentation

No pages yet.
EOF
    out=$("$self" --root "$tmp" 2>&1) && st=0 || st=$?
    if [ "$st" -eq 0 ] || ! printf '%s' "$out" | grep -q 'docs/page.md'; then
        echo "selftest case 4 failed: a page outside the Documentation index should fail naming it (exit $st): $out"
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
