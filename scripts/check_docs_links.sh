#!/usr/bin/env bash
# Gate: every local link in README.md and every .md file under docs/
# (when the directory exists), at any depth, points at a file that
# exists, and its #anchor, when it has one, is a heading in that file.
# Every page under docs/, at any depth, is also linked from README's
# Documentation index: the lines under the heading whose text is
# Documentation, up to the next heading of the same or a higher level;
# a link counts when it points at the page, with or without an anchor,
# and a link from another part of README.md does not. Fenced code
# blocks are code, not prose: no heading or link inside one counts. A
# heading may carry a closing ##, and a link may be written with ./,
# with a title, or in angle brackets. External links (http, https,
# mailto) are not checked. Silent when it passes; names the link when
# not.
# --selftest makes fourteen cases under a temporary directory: good
# links from the index, a missing file, a missing anchor, a page linked
# only from above the Documentation heading, a page in a subfolder of
# docs/ missing from the index and linked there, a broken link in such
# a page, a link and a Documentation heading inside a fenced example, a
# Documentation heading inside a fenced example, a fenced # comment
# inside the index, the four tolerated link and heading forms, an
# anchor into a fenced heading, a link inside a fenced example in
# README and in a page under docs/, a fenced block indented inside a
# list item, and a fence line with a label inside a block. Silent when
# it passes.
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

# fence_awk is the one awk function headings, index_links and
# check_file use, with the rule that applies it to every line. A fenced
# block is code, not prose: a fence opens with a line which, after at
# most three spaces, starts with three backticks or three tildes, and
# closes with a line which, after at most three spaces, starts with the
# same character as the block's fence, at least as many times, and
# nothing but spaces and tabs follows it. The text after an opening
# backtick fence (bash, say) is not part of the marker. Every line
# inside a block, the two fences included, is skipped.
fence_awk='
function fence(line,    s, n, c, m, i, rest) {
    skip = 0
    if (infence) {
        skip = 1
        s = line
        n = 0
        while (n < 3 && substr(s, 1, 1) == " ") { s = substr(s, 2); n++ }
        c = substr(s, 1, 1)
        if (c == substr(fmark, 1, 1)) {
            m = 0
            while (substr(s, m + 1, 1) == c) m++
            if (m >= flen) {
                rest = substr(s, m + 1)
                if (rest !~ /[^ \t]/) infence = 0
            }
        }
        return
    }
    s = line
    n = 0
    while (n < 3 && substr(s, 1, 1) == " ") { s = substr(s, 2); n++ }
    c = substr(s, 1, 1)
    if (c == "`" || c == "~") {
        m = 0
        while (substr(s, m + 1, 1) == c) m++
        if (m >= 3) {
            fmark = ""
            for (i = 0; i < m; i++) fmark = fmark c
            flen = m
            infence = 1
            skip = 1
        }
    }
}
{ fence($0); if (skip) next }
'

# link_dest turns what the link pattern captured into a destination: a
# link in angle brackets loses them, and a title carried after the
# destination is cut off at the first space or tab.
link_dest() { # $1 raw capture
    local d="$1"
    d="${d#<}"
    d="${d%>}"
    d="${d%%[[:blank:]]*}"
    printf '%s\n' "$d"
}

headings() { # $1 file: print the slug of every markdown heading in it
    awk "$fence_awk"'
        /^#+ / {
            line = $0
            sub(/^#+ /, "", line)
            sub(/[ \t]+#+[ \t]*$/, "", line) # a closing ## is not part of the text
            gsub(/^ +| +$/, "", line)
            print line
        }' "$1" | while IFS= read -r h; do slug "$h"; done
}

# index_links prints the link destinations in README's Documentation
# index: the lines under the heading whose text is Documentation, up to
# the next heading of the same or a higher level. A heading may carry a
# closing ##, and a link may be written with ./, with a title, or in
# angle brackets.
index_links() { # $1 README path
    awk "$fence_awk"'
        /^#+ / {
            line = $0
            level = 0
            while (substr(line, level + 1, 1) == "#") level++
            sub(/^#+ */, "", line)
            sub(/[ \t]+#+[ \t]*$/, "", line) # a closing ## is not part of the text
            gsub(/^ +| +$/, "", line)
            if (in_doc && level <= doc_level) exit
            if (!in_doc && line == "Documentation") { in_doc = 1; doc_level = level; next }
        }
        in_doc { print }
    ' "$1" | grep -oE '\]\(([^)]+)\)' | sed -E 's/^\]\((.*)\)$/\1/' \
        | while IFS= read -r l; do link_dest "$l"; done
}

check_file() { # $1 markdown file
    local md="$1" link dest anchor target_path slug ok=0
    while IFS= read -r link; do
        link=$(link_dest "$link")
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
    # Fenced blocks are code, not prose: the same fence filter that
    # headings and index_links use drops those lines before the links
    # are read. fence_awk alone prints nothing (its rule only skips),
    # so its rule is joined by a second one that prints what survives.
    done < <(awk "$fence_awk"'{ if (!skip) print }' "$md" | grep -oE '\]\(([^)]+)\)' | sed -E 's/^\]\((.*)\)$/\1/')
    return "$ok"
}

# pages finds every markdown page under $1/docs (when the directory
# exists), at any depth, sorted so the order is the same every run.
# bash 3.2 has no globstar, so find does the walking.
pages() { # $1 root
    [ -d "$1/docs" ] || return 0
    find "$1/docs" -type f -name '*.md' | sort
}

# check_index: every page under docs/ (when the directory exists), at
# any depth, is linked from README's Documentation index. A link counts
# when the path it points at is that page, with or without an anchor; a
# link from another part of README.md does not. A missing page is one
# line that names it.
check_index() { # $1 root
    local root="$1" page dest link lp linked bad=0
    [ -f "$root/README.md" ] || return 0
    while IFS= read -r page; do
        dest="${page#"$root"/}"
        linked=0
        while IFS= read -r link; do
            [ -n "$link" ] || continue
            link=$(link_dest "$link")
            case "$link" in
                http://* | https://* | mailto:*) continue ;;
            esac
            # The comparison is made with a leading ./ dropped.
            lp="${link%%#*}"
            lp="${lp#./}"
            if [ "$lp" = "$dest" ]; then
                linked=1
                break
            fi
        done < <(index_links "$root/README.md")
        if [ "$linked" -eq 0 ]; then
            echo "README.md: $dest is missing from the Documentation index"
            bad=1
        fi
    done < <(pages "$root")
    return "$bad"
}

run_gate() { # $1 root
    local root="$1" md bad=0
    if [ -e "$root/README.md" ]; then
        check_file "$root/README.md" || bad=1
    fi
    while IFS= read -r md; do
        check_file "$md" || bad=1
    done < <(pages "$root")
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

    # The flat page of case 4 goes; cases 5 and 6 live in a subfolder,
    # so the tree holds docs/sub/ only.
    rm -f "$tmp/docs/page.md"

    # A page in a subfolder of docs/ is read too. Missing from the
    # index, the gate fails and names docs/sub/page.md; linked in the
    # index as docs/sub/page.md, it passes in silence.
    mkdir -p "$tmp/docs/sub"
    printf '# Fake page\n\n## The Heading\n\ntext\n' > "$tmp/docs/sub/page.md"
    cat > "$tmp/README.md" <<'EOF'
# Fake readme

## Documentation

No pages yet.
EOF
    out=$("$self" --root "$tmp" 2>&1) && st=0 || st=$?
    if [ "$st" -eq 0 ] || ! printf '%s' "$out" | grep -q 'docs/sub/page.md'; then
        echo "selftest case 5 failed: a page in docs/sub missing from the index should fail naming it (exit $st): $out"
        ok=1
    fi
    cat > "$tmp/README.md" <<'EOF'
# Fake readme

## Documentation

- A [deep page](docs/sub/page.md).
EOF
    out=$("$self" --root "$tmp" 2>&1) && st=0 || st=$?
    if [ "$st" -ne 0 ] || [ -n "$out" ]; then
        echo "selftest case 5 failed: a page in docs/sub linked from the index should pass silently (exit $st)${out:+: $out}"
        ok=1
    fi

    # A broken link inside a page in a subfolder of docs/ fails and
    # names the page.
    printf '# Fake page\n\n## The Heading\n\nA [dangling](absent.md).\n' > "$tmp/docs/sub/page.md"
    cat > "$tmp/README.md" <<'EOF'
# Fake readme

## Documentation

- A [deep page](docs/sub/page.md).
EOF
    out=$("$self" --root "$tmp" 2>&1) && st=0 || st=$?
    if [ "$st" -eq 0 ] || ! printf '%s' "$out" | grep -q 'docs/sub/page.md'; then
        echo "selftest case 6 failed: a broken link inside docs/sub should fail naming the page (exit $st): $out"
        ok=1
    fi

    # The page is clean again for the fence cases 7 to 11.
    printf '# Fake page\n\n## The Heading\n\ntext\n' > "$tmp/docs/sub/page.md"

    # A link inside a fenced example above the real Documentation
    # heading is code, not an index link: the fence starts no index of
    # its own, and the real one does not hold the page, so the gate
    # fails and names it.
    cat > "$tmp/README.md" <<'EOF'
# Fake readme

```text
## Documentation

- A [deep page](docs/sub/page.md).
```

## Documentation

No pages yet.
EOF
    out=$("$self" --root "$tmp" 2>&1) && st=0 || st=$?
    if [ "$st" -eq 0 ] || ! printf '%s' "$out" | grep -q 'docs/sub/page.md'; then
        echo "selftest case 7 failed: a link inside a fenced example should not count for the index (exit $st): $out"
        ok=1
    fi

    # A ## Documentation inside a fenced example starts no index. With
    # no real one, the gate fails and names the page.
    cat > "$tmp/README.md" <<'EOF'
# Fake readme

```text
## Documentation

- A [deep page](docs/sub/page.md).
```

There is no real Documentation heading here.
EOF
    out=$("$self" --root "$tmp" 2>&1) && st=0 || st=$?
    if [ "$st" -eq 0 ] || ! printf '%s' "$out" | grep -q 'docs/sub/page.md'; then
        echo "selftest case 8 failed: a fenced ## Documentation should start no index (exit $st): $out"
        ok=1
    fi

    # A # comment inside a fenced block does not end the index: the
    # page linked after the block still counts, and the gate passes in
    # silence.
    printf '# First page\n' > "$tmp/docs/sub/first.md"
    cat > "$tmp/README.md" <<'EOF'
# Fake readme

## Documentation

- A [first page](docs/sub/first.md).

```sh
# comment
```

- A [deep page](docs/sub/page.md).
EOF
    out=$("$self" --root "$tmp" 2>&1) && st=0 || st=$?
    if [ "$st" -ne 0 ] || [ -n "$out" ]; then
        echo "selftest case 9 failed: a fenced # comment should not end the index (exit $st)${out:+: $out}"
        ok=1
    fi
    rm -f "$tmp/docs/sub/first.md"

    # Four forms of a heading or a link, each one alone making the
    # index complete: a closing ## on the Documentation heading, a ./
    # before the page, a title carried after the page, and the page in
    # angle brackets.
    local f1 f2 f3 f4 form i
    f1='## Documentation ##

- A [deep page](docs/sub/page.md).'
    f2='## Documentation

- A [deep page](./docs/sub/page.md).'
    f3='## Documentation

- A [deep page](docs/sub/page.md "the page").'
    f4='## Documentation

- A [deep page](<docs/sub/page.md>).'
    i=0
    for form in "$f1" "$f2" "$f3" "$f4"; do
        i=$((i + 1))
        printf '# Fake readme\n\n%s\n' "$form" > "$tmp/README.md"
        out=$("$self" --root "$tmp" 2>&1) && st=0 || st=$?
        if [ "$st" -ne 0 ] || [ -n "$out" ]; then
            echo "selftest case 10 failed: form $i should alone make the index complete (exit $st)${out:+: $out}"
            ok=1
        fi
    done

    # An anchor into a heading inside a fenced block of the page is no
    # anchor: the gate fails and names the link.
    printf '# Fake page\n\n```text\n# comment\n```\n\n## The Heading\n\ntext\n' > "$tmp/docs/sub/page.md"
    cat > "$tmp/README.md" <<'EOF'
# Fake readme

## Documentation

- A [comment](docs/sub/page.md#comment).
EOF
    out=$("$self" --root "$tmp" 2>&1) && st=0 || st=$?
    if [ "$st" -eq 0 ] || ! printf '%s' "$out" | grep -q 'page.md#comment'; then
        echo "selftest case 11 failed: an anchor into a fenced heading should fail naming the link (exit $st): $out"
        ok=1
    fi

    # A link inside a fenced example is code, not prose, in README and
    # in a page under docs/ alike: with everything else right, the gate
    # passes in silence.
    printf '# Fake page\n\n## The Heading\n\n```text\nA [the format](format.md) example.\n```\n\ntext\n' > "$tmp/docs/sub/page.md"
    cat > "$tmp/README.md" <<'EOF'
# Fake readme

```text
An example: [example](absent.md)
```

## Documentation

- A [deep page](docs/sub/page.md).
EOF
    out=$("$self" --root "$tmp" 2>&1) && st=0 || st=$?
    if [ "$st" -ne 0 ] || [ -n "$out" ]; then
        echo "selftest case 12 failed: a link inside a fenced example should not count in README or in a page (exit $st)${out:+: $out}"
        ok=1
    fi

    # A fenced block indented inside a list item closes the way
    # markdown writes it, indented like its opening fence: the page
    # linked after it still counts, and the gate passes in silence.
    printf '# First page\n' > "$tmp/docs/sub/first.md"
    cat > "$tmp/README.md" <<'EOF'
# Fake readme

## Documentation

- A [first page](docs/sub/first.md).

  ```sh
  # comment
  ```

- A [deep page](docs/sub/page.md).
EOF
    out=$("$self" --root "$tmp" 2>&1) && st=0 || st=$?
    if [ "$st" -ne 0 ] || [ -n "$out" ]; then
        echo "selftest case 13 failed: an indented closing fence should close the block (exit $st)${out:+: $out}"
        ok=1
    fi
    rm -f "$tmp/docs/sub/first.md"

    # A fence line with a label inside a block does not close it:
    # the heading and the link after it stay inside the block, so the
    # page is in no real index, and the gate fails and names it.
    cat > "$tmp/README.md" <<'EOF'
# Fake readme

```text
Here is how a shell fence is written:

```sh
echo hi

## Documentation

- A [deep page](docs/sub/page.md).
```

There is no real Documentation index here.
EOF
    out=$("$self" --root "$tmp" 2>&1) && st=0 || st=$?
    if [ "$st" -eq 0 ] || ! printf '%s' "$out" | grep -q 'docs/sub/page.md'; then
        echo "selftest case 14 failed: a fence line with a label inside a block should not close it (exit $st): $out"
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
