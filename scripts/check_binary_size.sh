#!/usr/bin/env bash
# binary-size: build one shape (light, default, full; default when
# nothing is given) and print bytes and compiled packages beside the
# caps in scripts/budget.conf. The build is `cargo build -q --release
# --locked -p omatik` with the shape's flags; packages are the unique
# names of `cargo tree --prefix none -p omatik -e normal,build` with the
# same flags, counted the way research/size-probes.md counted them.
# When musl binaries exist under target/<target>/release, their sizes
# are shown beside the host's; pass and fail are decided on the host
# build. Exits 1 when a cap is passed. OMATIK_BUDGET_CONF overrides the
# caps file (the selftest uses it).
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
CONF="${OMATIK_BUDGET_CONF:-$ROOT/scripts/budget.conf}"
tmp="" # the selftest's throwaway tree; cleaned by the EXIT trap

load_caps() {
    local line
    while IFS= read -r line; do
        [ -z "$line" ] && continue
        case "$line" in \#*) continue ;; esac
        if printf '%s' "$line" | grep -qE '^[A-Z_]+=[0-9]+$'; then
            eval "$line"
        else
            echo "check_binary_size: bad line in $CONF: $line" >&2
            exit 2
        fi
    done < "$CONF"
}

shape_flags() { # $1 shape: print the build flags
    case "$1" in
        light) echo "--no-default-features" ;;
        default) echo "" ;;
        full) echo "--features mcp-http" ;;
        *) echo "check_binary_size: unknown shape: $1 (light, default, full)" >&2; return 2 ;;
    esac
}

run_gate() { # $1 shape
    local shape="$1" flags bin bytes packages size_cap pkg_cap musl fails=0
    flags=$(shape_flags "$shape") || return $?
    load_caps
    case "$shape" in
        light) size_cap="$LIGHT_SIZE_CAP"; pkg_cap="$LIGHT_PACKAGES_CAP" ;;
        default) size_cap="$DEFAULT_SIZE_CAP"; pkg_cap="$DEFAULT_PACKAGES_CAP" ;;
        full) size_cap="$FULL_SIZE_CAP"; pkg_cap="$FULL_PACKAGES_CAP" ;;
    esac

    if [ -n "$flags" ]; then
        # shellcheck disable=SC2086
        cargo build -q --release --locked -p omatik $flags
        # shellcheck disable=SC2086
        packages=$(cargo tree -q --prefix none -p omatik -e normal,build $flags | awk '{print $1}' | sort -u | wc -l | tr -d '[:space:]')
    else
        cargo build -q --release --locked -p omatik
        packages=$(cargo tree -q --prefix none -p omatik -e normal,build | awk '{print $1}' | sort -u | wc -l | tr -d '[:space:]')
    fi

    bin="${CARGO_TARGET_DIR:-$PWD/target}/release/omatik"
    if [ ! -e "$bin" ]; then
        echo "check_binary_size: the build left no binary at $bin" >&2
        return 1
    fi
    bytes=$(wc -c < "$bin" | tr -d '[:space:]')

    if [ "$bytes" -gt "$size_cap" ]; then
        echo "$shape: $bytes bytes is over its cap of $size_cap: FAIL"
        fails=1
    else
        echo "$shape: $bytes bytes (cap $size_cap) pass"
    fi
    if [ "$packages" -gt "$pkg_cap" ]; then
        echo "$shape: $packages packages is over its cap of $pkg_cap: FAIL"
        fails=1
    else
        echo "$shape: $packages packages (cap $pkg_cap) pass"
    fi

    for musl in "${CARGO_TARGET_DIR:-$PWD/target}"/x86_64-unknown-linux-musl/release/omatik \
                "${CARGO_TARGET_DIR:-$PWD/target}"/aarch64-unknown-linux-musl/release/omatik; do
        if [ -e "$musl" ]; then
            echo "$musl: $(wc -c < "$musl" | tr -d '[:space:]') bytes"
        fi
    done

    return "$fails"
}

selftest() {
    local ok=0 out st
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
    mkdir -p "$tmp/bin"
    printf '#!/usr/bin/env bash\ncase "$1" in\n  build) mkdir -p "$PWD/target/release"; head -c "$STUB_SIZE" /dev/zero > "$PWD/target/release/omatik" ;;\n  tree) printf "omatik v0.1.0\\nserde v1.0.0\\nlibc v0.2.0\\n" ;;\nesac\nexit 0\n' > "$tmp/bin/cargo"
    chmod +x "$tmp/bin/cargo"
    printf 'LIGHT_SIZE_CAP=6000000\nLIGHT_PACKAGES_CAP=130\nDEFAULT_SIZE_CAP=8000000\nDEFAULT_PACKAGES_CAP=160\nFULL_SIZE_CAP=12000000\nFULL_PACKAGES_CAP=240\n' > "$tmp/budget.conf"

    # Under the caps: two pass lines, exit 0.
    out=$(cd "$tmp" && PATH="$tmp/bin:$PATH" STUB_SIZE=100 OMATIK_BUDGET_CONF="$tmp/budget.conf" "$ROOT/scripts/check_binary_size.sh" default 2>&1) && st=0 || st=$?
    if [ "$st" -ne 0 ] || ! printf '%s' "$out" | grep -q '100 bytes (cap 8000000) pass' || ! printf '%s' "$out" | grep -q '3 packages (cap 160) pass'; then
        echo "selftest case 1 failed: under the caps should pass (exit $st): $out"
        ok=1
    fi

    # A size cap below the stub's size fails and names the cap.
    sed 's/^DEFAULT_SIZE_CAP=8000000$/DEFAULT_SIZE_CAP=50/' "$tmp/budget.conf" > "$tmp/low-size.conf"
    out=$(cd "$tmp" && PATH="$tmp/bin:$PATH" STUB_SIZE=100 OMATIK_BUDGET_CONF="$tmp/low-size.conf" "$ROOT/scripts/check_binary_size.sh" default 2>&1) && st=0 || st=$?
    if [ "$st" -eq 0 ] || ! printf '%s' "$out" | grep -q 'cap of 50'; then
        echo "selftest case 2 failed: a size cap below the build should fail naming the cap (exit $st): $out"
        ok=1
    fi

    # A package cap below the stub's tree fails and names the cap.
    sed 's/^DEFAULT_PACKAGES_CAP=160$/DEFAULT_PACKAGES_CAP=2/' "$tmp/budget.conf" > "$tmp/low-pkg.conf"
    out=$(cd "$tmp" && PATH="$tmp/bin:$PATH" STUB_SIZE=100 OMATIK_BUDGET_CONF="$tmp/low-pkg.conf" "$ROOT/scripts/check_binary_size.sh" default 2>&1) && st=0 || st=$?
    if [ "$st" -eq 0 ] || ! printf '%s' "$out" | grep -q 'cap of 2'; then
        echo "selftest case 3 failed: a package cap below the tree should fail naming the cap (exit $st): $out"
        ok=1
    fi

    return "$ok"
}

case "${1:-}" in
    --selftest) selftest ;;
    "") run_gate default ;;
    *) run_gate "$1" ;;
esac
