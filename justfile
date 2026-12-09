# omatik's own recipes. Silent when they pass; what failed is named when not.
set quiet

# List the recipes.
default:
    @just --list

# Run every script under scripts/ that has a --selftest mode. Silent when
# all pass; a failing script's output is printed with the failure.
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
