# Recipes are silent on success and announce only on failure. `set quiet`
# stops just from echoing each recipe line; a failing recipe still prints
# just's `error: Recipe ... failed` line plus the underlying tool's stderr.
set quiet

# Run a command via the shell, printing its combined output only when it
# fails. Agent-facing gates route through this so a green run costs zero
# output tokens while a red one replays the full log with its exit code.
[private]
quietly command:
    #!/usr/bin/env bash
    set -euo pipefail
    # V=1 passes the command straight through (the make convention).
    if [ "${V:-0}" != "0" ]; then
        exec bash -c '{{command}}'
    fi
    out="$(mktemp)"
    set +e
    bash -c '{{command}}' >"$out" 2>&1
    status=$?
    set -e
    if [ "$status" -ne 0 ]; then
        cat "$out"
        rm -f "$out"
        exit "$status"
    fi
    rm -f "$out"

name := 'dropterm'
appid := 'io.github.l1br3_io.dropterm'

rootdir := ''
prefix := '/usr'

base-dir := absolute_path(clean(rootdir / prefix))

# Absolute by default (justfile_directory, not cwd, so a `just`
# invoked from a subdirectory still resolves): `dev-install`
# symlinks `dev-image` into `~/.local/bin`, and a relative symlink
# target would resolve from the link's directory there — the
# silently-dead-launcher F12 lesson. Every other consumer runs from
# the justfile directory, where absolute paths work identically.
cargo-target-dir := env('CARGO_TARGET_DIR', justfile_directory() / 'target')
bin-src := cargo-target-dir / 'release' / name
bin-dst := base-dir / 'bin' / name
debug-bin := cargo-target-dir / 'debug' / name

# rustup installs cargo into CARGO_HOME/bin, which is not on PATH in
# the shell that first bootstraps it — and recipes each run their own
# shell, so an install by one recipe does not carry to the next.
# Prepending it for every recipe lets the same `just build-all` that
# just installed the toolchain immediately run it. A nonexistent PATH
# entry is harmless: under `sudo just` the home is root's and the
# entry simply never matches anything. The join separator follows the
# host: ':' everywhere, ';' on Windows — a ':'-joined PATH there is
# neither a valid Windows PATH nor one the MSYS shell can convert, so
# every recipe's tool lookups would break before its first command.
path-sep := if os() == 'windows' { ';' } else { ':' }
export PATH := env('CARGO_HOME', home_directory() / '.cargo') / 'bin' + path-sep + env('PATH', '')

# The host OS from just's own probe ('macos', 'linux', …). The dev
# harness branches on it — the memory fence and the desktop file are
# Linux organs with no mac counterpart — and `deps` makes the same
# split inside its own shell (uname -s there, os() here).
host-os := os()

# Where the dev launcher lives. On Linux the launcher is a
# fence-wrapping script (see `dev-install`), not a bare symlink, so
# every launch of the dev identity rides the memory cap; on macOS
# there is no fence, and the same path is a plain exec wrapper. It
# carries a `-dev` suffix so it never shadows an installed release:
# `dropterm` on PATH is always the installed copy, `dropterm-dev`
# always the dev build.
dev-bin-dir := env('XDG_BIN_HOME', home_directory() / '.local' / 'bin')
dev-bin := dev-bin-dir / (name + '-dev')

# The dev identity's own binary image. The feature-flagged build is
# COPIED here (never symlinked to the shared debug bin): a plain
# `cargo build`/`cargo test` — including inside `just check` —
# rebuilds `target/debug/dropterm` WITHOUT the
# `dev-identity` feature, and a launcher pointing at that shared
# path would silently flip to release identity: its next launch
# would activate (and toggle) the installed release instead of the
# dev instance. The image only ever changes through `dev-install` /
# `dev-reload`, so the dev identity cannot be overridden by an
# unrelated build.
dev-image := cargo-target-dir / 'debug' / (name + '-dev-image')

# The dev recipes build the debug binaries re-identified as `.Dev`
# (the dev-identity cargo feature): their own single-instance slot,
# bus name, config file, and session, so a dev cycle never touches
# an installed release's.
dev-identity-args := '--features=dev-identity'

# The dev instance's memory fence — `just mem-churn`'s daily twin:
# every `dev-reload` launch rides a systemd-run scope, so a runaway
# dev build dies at its own cgroup (the telemetry curve waits in the
# `.Dev` state log for the post-mortem) instead of OOM-ing the host
# the 47.1 GB way. Roomier than the probe's pin on purpose: the
# scope inherits every PTY child, and the dev instance's daily job
# is running this repo's builds inside itself. Both overridable by
# env for a heavy session; the churn probe's cap stays hard-pinned.
dev-mem-max := env('DROPTERM_DEV_MEM_MAX', '4G')
dev-mem-high := env('DROPTERM_DEV_MEM_HIGH', '3G')

# The launcher's exec prefix, baked into `dev-install`'s heredoc: the
# Linux fence (its caps above, baked as launch-time-overridable
# literals) or a bare exec where no fence exists (macOS).
dev-launcher-prefix := if host-os == "macos" { 'exec' } else {
    'exec systemd-run --user --scope --quiet -p MemoryMax="${DROPTERM_DEV_MEM_MAX:-4G}" -p MemoryHigh="${DROPTERM_DEV_MEM_HIGH:-3G}" -p MemorySwapMax=0 --'
}

# Show all recipes when `just` is run with no arguments (without a
# default recipe, just runs the first one — dev-image-install —
# silently, under `set quiet`).
default:
    just --list --unsorted

# Installs the freshly built dev-identity debug binary to the dev
# image path. Every consumer of the dev identity (the launcher,
# `dev-reload`, the `act` recipes) runs the image, never the shared
# debug bin.
dev-image-install:
    #!/usr/bin/env sh
    set -eu
    # BSD install (macOS) has no -D; the image's parent target/debug
    # exists by the time the build that produced debug-bin finished.
    if [ "$(uname -s)" = "Darwin" ]; then
        install -m0755 {{debug-bin}} {{dev-image}}
    else
        install -Dm0755 {{debug-bin}} {{dev-image}}
    fi

# `pkill -f` pattern matching only the dev instance — the launcher's
# `-dev` name, the dev image's target path, or the debug binary's
# target path with a `( |$)` guard so it stops at the binary name.
# Each alternative's first character is bracketed so the pattern
# cannot match this recipe's own `sh -c` command line. The installed
# release never matches — leaving it running through a dev cycle is
# the point of the dev-identity split.
dev-kill-pattern := '[d]ropterm-dev|[t]arget/debug/dropterm-dev-image( |$)|[t]arget/debug/dropterm( |$)'

desktop := appid + '.desktop'
desktop-src := 'res' / desktop
desktop-dst := clean(rootdir / prefix) / 'share' / 'applications' / desktop

metainfo := appid + '.metainfo.xml'
metainfo-src := 'res' / metainfo
metainfo-dst := clean(rootdir / prefix) / 'share' / 'metainfo' / metainfo

icon-src := 'res' / 'icons' / 'hicolor' / 'scalable' / 'apps' / (appid + '.svg')
icon-dst := clean(rootdir / prefix) / 'share' / 'icons' / 'hicolor' / 'scalable' / 'apps' / (appid + '.svg')

# The installed extended completions tier (suggest-embed spec): the
# generated data file the XDG walk finds behind the
# `autosuggestions_completions_extended` toggle — never embedded,
# sitting in the app id's own share directory.
completions-extended-src := 'data' / 'completions-extended.toml'
completions-extended-dir := clean(rootdir / prefix) / 'share' / appid
completions-extended-dst := completions-extended-dir / 'completions-extended.toml'

# The GNOME Shell extension (gnome-extension F1, F10): a companion the
# tarball carries beside the binary. Its uuid is the name of the
# directory the Shell looks for it in, so it is spelled here once and
# every path below derives from it; a pin in `main.rs` holds it to the
# extension's own metadata. The seven runtime files are staged and
# nothing else is: no test, no dev tool, no package manifest.
ext-uuid := 'dropterm@l1br3-io.github.io'
ext-dir := 'gnome-extension'
ext-dst := clean(rootdir / prefix) / 'share' / 'gnome-shell' / 'extensions' / ext-uuid

# Where the dev identity's desktop file lands.
dev-data-dir := env('XDG_DATA_HOME', home_directory() / '.local' / 'share')

# macOS only: the root the dev completions seat under — the
# data_local_dir suggest.rs's walk reads first on this platform
# (~/Library/Application Support). Linux seats under dev-data-dir
# and never touches this.
dev-mac-data-dir := home_directory() / 'Library' / 'Application Support'

# The dev terminal's desktop file: the res/ original with the dev
# name, Exec, and StartupWMClass, generated here so the desktop
# contract has one source of truth. The stem
# is the dev identity's app id — the window switcher matches the
# clipboard-anchor toplevel (always mapped) by it, and without the
# file the dev anchor lists as "unknown". NoDisplay is set by the
# generator itself (the res/ original lists the release icon, so it
# carries no flag to inherit): the dev build stays a keybind app,
# not a second app-grid entry beside the release icon.
# The res/ original's MimeType line is dropped on the way: only the
# installed release registers the dropterm:// scheme, since two
# handlers for one scheme would shadow each other.
dev-desktop := dev-data-dir / 'applications' / (appid + '.Dev.desktop')

# `cargo fmt --check` + `cargo clippy -D warnings` + `cargo test` +
# the docs link gate, all across the workspace, then the GNOME Shell
# extension's own gate (`ext-check`, the one gate that needs Node).
# Union features are fine here: nothing renders in tests or lints.
# Release/install recipes stay per-package. clippy and test also run
# each package once with `--features dev-identity`: cfg'd-out identity
# code otherwise never compiles and breaks invisibly.
check: fmt-check clippy test size-check docs-check ext-check

# Format the whole workspace, or only the files a change touched.
# With no arguments this is `cargo fmt --all` — the module's closing
# run, once, at its checkpoint before `just check`. With arguments,
# only the named files are formatted, so a change that needs
# formatting formats what it touched and leaves every other file
# alone:
#
#   just fmt dropterm/src/core/terminal/suggest.rs  -> that file
#   just fmt src/core/terminal                      -> every .rs under it
#   just fmt dropterm/tests/plugin_schema_pins.rs
#
# A path may be repo-relative or crate-relative (`dropterm/` and
# `src/` both optional), resolved the way `test` resolves one, and a
# directory formats every `.rs` file under it. A path that does not
# exist, lies outside the crate, or is not Rust is refused rather
# than skipped: `cargo fmt --all` formats dropterm/ alone and never
# carried/, whose sources stay as carried.
#
# `cargo fmt` cannot be narrowed — a file after its `--` joins the
# whole run, it never replaces it — so the targeted run is rustfmt
# itself: the command `cargo fmt` builds for the crate (its `-v` line
# is `rustfmt --edition 2024 …`) with a shorter file list. The
# edition is read from the crate's manifest, as `release` reads the
# version, so an edition bump cannot leave the two runs disagreeing
# at fmt-check. rustfmt formats a file together with the out-of-line
# modules it declares, so a module's parent file carries its
# children. Bare, the whole workspace; with paths, only those files.
fmt *args:
    #!/usr/bin/env bash
    set -euo pipefail
    j="{{just_executable()}}"

    # Script recipes are handed their parameters only as interpolation,
    # not as positional arguments, so materialise them here (see `test`).
    set -- {{args}}

    # No paths: the whole workspace, as before.
    if [ "$#" -eq 0 ]; then
        "$j" quietly 'cargo fmt --all'
        exit 0
    fi

    files=()
    for p in "$@"; do
        case "$p" in
            --) continue ;;    # just's separator; the path branch needs none
            -*)
                echo "fmt: '$p' is not a source path - the targeted run takes paths alone, and the whole-workspace check is just fmt-check" >&2
                exit 1
                ;;
        esac

        # Normalise to the repo-relative path, accepting the crate's own
        # spelling too (`src/x.rs`, `dropterm/src/x.rs`, `x.rs`), as
        # `test` does; a trailing slash on a directory is stripped first.
        p="${p%/}"
        if [ -e "$p" ]; then
            :
        elif [ -e "dropterm/$p" ]; then
            p="dropterm/$p"
        elif [ -e "dropterm/src/$p" ]; then
            p="dropterm/src/$p"
        else
            echo "fmt: no such path: $p" >&2
            exit 1
        fi

        case "$p" in
            dropterm | dropterm/*) ;;
            *)
                echo "fmt: '$p' is outside dropterm/ - cargo fmt --all formats the crate alone, never carried/" >&2
                exit 1
                ;;
        esac

        if [ -d "$p" ]; then
            found=0
            while IFS= read -r f; do
                files+=("$f")
                found=1
            done < <(find "$p" -name '*.rs' | sort)
            if [ "$found" -eq 0 ]; then
                echo "fmt: no .rs file under '$p'" >&2
                exit 1
            fi
        elif [ -f "$p" ]; then
            case "$p" in
                *.rs) files+=("$p") ;;
                *)
                    echo "fmt: '$p' is not a Rust source file" >&2
                    exit 1
                    ;;
            esac
        else
            echo "fmt: '$p' is neither a file nor a directory" >&2
            exit 1
        fi
    done

    if [ "${#files[@]}" -eq 0 ]; then
        echo "fmt: no path given - name the files to format, or run bare for the whole workspace" >&2
        exit 1
    fi

    # The edition `cargo fmt` passes the crate: the manifest's
    # `edition = "…"` line, its first, read the way `release` reads the
    # version. Anything but a four-digit year stops the run rather than
    # formatting to a guessed edition.
    edition="$(sed -n 's/^edition = "\(.*\)"$/\1/p' dropterm/Cargo.toml | head -n1)"
    case "$edition" in
        [0-9][0-9][0-9][0-9]) ;;
        *)
            echo "fmt: cannot read dropterm/Cargo.toml's edition line" >&2
            exit 1
            ;;
    esac

    "$j" quietly "rustfmt --edition $edition $(printf '%q ' "${files[@]}")"

fmt-check:
    cargo fmt --check --all

clippy *args:
    {{just_executable()}} quietly 'cargo clippy --all-targets --workspace --locked {{args}} -- -D warnings'
    {{just_executable()}} quietly 'cargo clippy --all-targets -p {{name}} --locked --features dev-identity {{args}} -- -D warnings'

# Run the test suite, or target part of it. With no arguments this is
# the whole workspace, then the package once more under the
# dev-identity feature (the two invocations `check` rides).
#
# An argument that names a source path is converted to that module's
# own libtest filter, so a change can run its module instead of the
# suite while building:
#
#   just test dropterm/src/terminal/suggest.rs  -> terminal::suggest
#   just test src/core/terminal                 -> core::terminal
#   just test dropterm/tests/plugin_schema_pins.rs -> --test plugin_schema_pins
#
# A path may be repo-relative or crate-relative (`dropterm/` and `src/`
# both optional), and a directory targets everything under it. Any
# other argument is a libtest substring filter or a cargo flag and
# passes through untouched (`just test suggest`, or
# `just test -- --test-threads=1`). Paths and filters cannot share a
# call: libtest takes one filter per run, so several paths run one
# filter at a time. A path that does not exist is refused rather than
# silently matching nothing.
test *args:
    #!/usr/bin/env bash
    set -euo pipefail
    j="{{just_executable()}}"

    # Script recipes are handed their parameters only as interpolation,
    # not as positional arguments, so materialise them here. Expansion
    # is the same raw word-splitting the two cargo lines below always
    # did.
    set -- {{args}}

    paths=()
    words=()
    for arg in "$@"; do
        case "$arg" in
            --) ;;                # just's separator; the path branch needs none
            -*) words+=("$arg") ;;
            */* | *.rs) paths+=("$arg") ;;
            *) words+=("$arg") ;;
        esac
    done

    # No paths: cargo's own argument handling, byte-identical to before.
    if [ "${#paths[@]}" -eq 0 ]; then
        "$j" quietly 'cargo test --workspace --locked {{args}}'
        "$j" quietly 'cargo test -p {{name}} --locked --features dev-identity {{args}}'
        exit 0
    fi

    if [ "${#words[@]}" -ne 0 ]; then
        echo "test: give source paths or test filters/flags, not both (libtest takes one filter)" >&2
        exit 1
    fi

    filters=()
    for p in "${paths[@]}"; do
        # Normalise to the repo-relative path, accepting the crate's own
        # spelling too: `src/x.rs`, `dropterm/src/x.rs`, and `x.rs`. A
        # trailing slash on a directory is stripped first.
        p="${p%/}"
        if [ -e "$p" ]; then
            :
        elif [ -e "dropterm/$p" ]; then
            p="dropterm/$p"
        elif [ -e "dropterm/src/$p" ]; then
            p="dropterm/src/$p"
        else
            echo "test: no such path: $p" >&2
            exit 1
        fi

        case "$p" in
            dropterm/src)
                f=""
                ;;
            dropterm/tests)
                f="--tests"
                ;;
            dropterm/tests/*)
                f="${p##*/}"
                f="--test ${f%.rs}"
                ;;
            dropterm/src/*)
                f="${p#dropterm/src/}"
                f="${f%.rs}"
                case "$f" in
                    lib | main) f="" ;;
                    */mod) f="${f%/mod}" ;;
                    mod) f="" ;;
                esac
                f="${f//\//::}"
                ;;
            *)
                echo "test: '$p' is not under dropterm/src or dropterm/tests" >&2
                exit 1
                ;;
        esac

        duplicate=0
        if [ "${#filters[@]}" -gt 0 ]; then
            for existing in "${filters[@]}"; do
                if [ "$existing" = "$f" ]; then
                    duplicate=1
                    break
                fi
            done
        fi
        if [ "$duplicate" -eq 0 ]; then
            filters+=("$f")
        fi
    done

    for f in "${filters[@]}"; do
        if [ -n "$f" ]; then
            "$j" quietly "cargo test --workspace --locked $f"
            "$j" quietly "cargo test -p {{name}} --locked --features dev-identity $f"
        else
            "$j" quietly 'cargo test --workspace --locked'
            "$j" quietly 'cargo test -p {{name}} --locked --features dev-identity'
        fi
    done

# The GitHub CI replayed locally, check and validate jobs, in ci.yml's
# own step order: the two validators, then fmt-check, clippy, the suite
# (with the workflow's one-retry flake wrapper), docs-check, the
# extension gate, the release build. The runner fact a recipe CAN fake
# is faked: a public-repo ubuntu-24.04 runner carries 4 vCPUs, and the
# suite's flake family is exactly a race, so the harness runs
# RUST_TEST_THREADS=4 where plain `just test` on this box would spread
# across every core. The rest is honest by comment: the workflow's
# rust-toolchain pin is checked against the local rustc and warns on
# drift (clippy is not monotonic across versions, so a drifted pin
# lints code CI never sees), the session is not headless (no test is
# known to branch on it, so nothing is unset), and the macos and
# windows jobs are other platforms, out of a Linux replay's scope.
# Each validator skips with a line when its tool is absent (CI
# apt-installs them; deps does not), so a green run missing
# appstreamcli names its own gap. Linux only: a mac replay would run
# the suite the macos job deliberately defers (its runner-side reds,
# 2026-12-05), and the windows job gates on a build alone, so a
# non-Linux host gets the one-line refusal ext-deps and check-windows
# use rather than a false copy.
ci:
    #!/usr/bin/env bash
    set -euo pipefail
    j="{{just_executable()}}"

    # ci.yml's check and validate jobs are the ubuntu runner's; the
    # macos and windows jobs gate on their own runners and have no
    # faithful local replay here.
    if [ "$(uname -s)" != "Linux" ]; then
        echo "ci: replays ci.yml's Linux jobs - the macos and windows jobs gate on their own runners, so this recipe runs on Linux only" >&2
        exit 1
    fi

    # ci.yml's validate job: desktop-file-validate, then the Flathub
    # bar on the metainfo (--no-net, the workflow's own flags).
    if command -v desktop-file-validate >/dev/null 2>&1; then
        "$j" quietly 'desktop-file-validate res/io.github.l1br3_io.dropterm.desktop'
    else
        echo "ci: desktop-file-validate absent - the desktop-file step is skipped (sudo apt install desktop-file-utils)" >&2
    fi
    if command -v appstreamcli >/dev/null 2>&1; then
        "$j" quietly 'appstreamcli validate --no-net res/io.github.l1br3_io.dropterm.metainfo.xml'
    else
        echo "ci: appstreamcli absent - the metainfo step is skipped (sudo apt install appstream)" >&2
    fi

    # ci.yml's rust-toolchain pin against the local rustc. A warning,
    # not a gate: the fix is the workflow's own rule, bump both sides
    # together.
    pin="$(sed -n 's/.*rust-toolchain@\([0-9][0-9.]*\).*/\1/p' .github/workflows/ci.yml | head -n1)"
    have="$(rustc -vV 2>/dev/null | sed -n 's/^release: //p' || true)"
    if [ -n "$pin" ] && [ -n "$have" ] && [ "$have" != "$pin" ]; then
        echo "ci: local rustc is $have, CI pins $pin (.github/workflows/ci.yml) - this replay lints a toolchain CI does not" >&2
    fi

    "$j" fmt-check
    "$j" clippy
    "$j" ci-test
    "$j" docs-check
    "$j" ext-check
    "$j" build-release

# ci.yml's Test step: plain `just test`, both invocations, CI's exact
# command line, under the runner's four threads via the harness env
# (RUST_TEST_THREADS, not a --test-threads arg, keeps the command
# byte-identical to CI's while pinning the knob), wrapped in the
# workflow's one-retry flake wrapper: a first pass that sheds a victim
# pair (the suggest recipe family) gets exactly one more, and a red
# that repeats stays red.
[private]
ci-test:
    #!/usr/bin/env bash
    set -euo pipefail
    j="{{just_executable()}}"
    set +e
    RUST_TEST_THREADS=4 "$j" test
    status=$?
    set -e
    if [ "$status" -ne 0 ]; then
        echo "ci: the Linux suite flaked a pass (the suggest recipe family) - one retry" >&2
        RUST_TEST_THREADS=4 "$j" test
    fi

# ── The GNOME Shell extension's gate ──
#
# `ext-check` is lint, format, and import order through the one pinned
# dev tool, then the extension's node tests; `ext-test` is the tests
# alone. Node 22 or later must be on PATH. These are the only recipes
# that need it, so the requirement lives here and not in `deps`, which
# gates building and installing the binary and needs no Node: a machine
# without it builds and installs as before. A missing or older Node
# fails with one line and installs nothing.
#
# The dev tool is installed from its committed lockfile, scripts
# blocked, only when its binary is absent: the one network step, once
# per machine. CI runs the same line in its own step.
[private]
ext-deps:
    #!/usr/bin/env bash
    set -euo pipefail
    version="$(node --version 2>/dev/null || true)"
    major="${version#v}"
    major="${major%%.*}"
    case "$major" in ''|*[!0-9]*) major=none ;; esac
    if [ "$major" = none ] || [ "$major" -lt 22 ]; then
        echo "ext: the extension gate needs node 22 or later on PATH (found: $major); it installs no Node" >&2
        exit 1
    fi
    if [ ! -x gnome-extension/node_modules/.bin/biome ]; then
        {{just_executable()}} quietly 'cd gnome-extension && npm ci --ignore-scripts --no-audit --no-fund'
    fi

# Runs node's built-in runner over gnome-extension/test/, silently,
# and fails a run in which zero tests executed: `node --test` exits 0
# on a directory that holds no test file, so a moved or emptied test/
# would pass the gate without testing anything. The TAP reporter makes
# the counts plain lines when the output is piped.
[private]
ext-run-tests:
    #!/usr/bin/env bash
    set -euo pipefail
    out="$(mktemp)"
    trap 'rm -f "$out"' EXIT
    status=0
    (cd gnome-extension && node --test --test-reporter=tap) >"$out" 2>&1 || status=$?
    count() { sed -n "s/^# $1 \([0-9][0-9]*\)\$/\1/p" "$out" | head -n1; }
    tests="$(count tests)"
    if [ "$status" -ne 0 ] || [ "$(count fail)" != 0 ] || [ -z "$tests" ] || [ "$tests" -lt 1 ]; then
        cat "$out"
        if [ -z "$tests" ] || [ "$tests" -lt 1 ]; then
            echo "ext-test: ${tests:-0} tests ran under gnome-extension/test/; the gate refuses an empty run" >&2
        fi
        exit 1
    fi

# The extension's tests alone.
ext-test: ext-deps
    {{just_executable()}} ext-run-tests

# The extension's whole gate: `biome check .`, then the tests.
ext-check: ext-deps
    {{just_executable()}} quietly 'cd gnome-extension && node_modules/.bin/biome check .'
    {{just_executable()}} ext-run-tests

# Cross-checks the whole workspace (every target) for Windows from Linux
# (windows-build, W9). Not part of `just check`: the Linux gate must not
# need the cross tools. Fails with one line naming both installs when
# either is missing, and installs nothing.
check-windows:
    #!/usr/bin/env bash
    set -euo pipefail
    targets="$(rustup target list --installed 2>/dev/null || true)"
    if ! printf '%s\n' "$targets" | grep -qx 'x86_64-pc-windows-gnu' \
        || ! command -v x86_64-w64-mingw32-gcc >/dev/null 2>&1; then
        echo "check-windows: missing: rustup target add x86_64-pc-windows-gnu; sudo apt install gcc-mingw-w64-x86-64" >&2
        exit 1
    fi
    {{just_executable()}} quietly 'cargo check --workspace --all-targets --locked --target x86_64-pc-windows-gnu'

# The incident probe as a recipe (ram-leak rl-1): the real-rc
# toggle churn test is ignore-gated because its growth path must
# only ever run under a hard cap — until now the pinned
# systemd-run scope lived only in the test's doc comment, retyped
# by hand each run. The caps are the incident's own (2G max,
# 1536M high, no swap): a live regression dies at the cgroup with
# the per-cycle VmRSS curve already printed, never at the host's
# OOM killer. Not routed through `quietly` — the curve is the
# deliverable. Owner-run: the input is the real login rc, which
# no agent shell has.
mem-churn:
    systemd-run --user --scope -p MemoryMax=2G -p MemoryHigh=1536M \
      -p MemorySwapMax=0 -- cargo test -p {{name}} --locked --lib \
      real_rc_toggle_churn_rss_curve -- --ignored --test-threads=1 \
      --nocapture

# Docs drift gate: every internal markdown link — relative path and
# in-file anchor — in README.md, CONTRIBUTING.md, docs/, and .github
# must resolve.
# External (http/mailto) links are out of scope. Silent on success;
# failures name the file and the dangling link.
docs-check:
    #!/usr/bin/env python3
    import re, subprocess, sys
    from pathlib import Path
    files = [
        f
        for f in [Path("README.md"), Path("CONTRIBUTING.md"), *sorted(Path("docs").rglob("*.md")), *sorted(Path("docs").rglob("*.mdx")), *sorted(Path(".github").rglob("*.md")), *sorted(Path("examples").rglob("*.md")), *sorted(Path("keys").rglob("*.md")), Path("carried/README.md")]
        # A local `just docs-serve` leaves its build output under
        # docs/_site/ — gitignored, and not source to lint. carried/
        # beyond its README is the vendored gpui-component tree; its
        # docs mentions are its own. docs/node_modules/ is the docs
        # toolchain's install (just docs-install): npm's own READMEs are
        # not source to lint either.
        if (
            "/_site/" not in f.as_posix()
            and "carried/gpui-component/" not in f.as_posix()
            and "/node_modules/" not in f.as_posix()
        )
    ]
    link = re.compile(r"\[[^\]]*\]\(([^)\s]+)(?:\s+\"[^\"]*\")?\)")
    def anchors(text):
        heads = re.findall(r"^#+\s+(.*)$", text, re.M)
        return {re.sub(r"\s+", "-", re.sub(r"[^\w\s-]", "", h.strip().lower())) for h in heads}
    bad = []
    for f in files:
        text = f.read_text(encoding="utf-8")
        own = anchors(text)
        for target in link.findall(text):
            if "://" in target or target.startswith("mailto:"):
                continue
            path, _, frag = target.partition("#")
            if path:
                resolved = (f.parent / path).resolve()
                if not resolved.is_file():
                    # A static file (llms.txt and friends) lives under
                    # docs/static/ and serves at the site root: the
                    # rendered page's relative link resolves there.
                    resolved = Path("docs/static") / Path(path).name
                if not resolved.is_file():
                    bad.append(f"{f}: missing file {target}")
                    continue
                if frag and frag not in anchors(resolved.read_text(encoding="utf-8")):
                    bad.append(f"{f}: missing anchor {target}")
            elif frag and frag not in own:
                bad.append(f"{f}: missing anchor {target}")
    if bad:
        raise SystemExit("dangling doc links:\n  " + "\n  ".join(bad))
    # The docs navigation gate and its tests (docs-nav) ride here, after
    # the link lint, with the word-budget gate and its tests beside
    # them (site-structure DS-8), and the llms.txt generator's check
    # and tests (DS-3: the file is generated, never hand-edited).
    # Captured and replayed only on failure — the same discipline as
    # `quietly` — so a green `just check` stays silent.
    for cmd in (
        [sys.executable, "scripts/check_docs_nav.py"],
        [sys.executable, "-m", "unittest", "scripts/check_docs_nav_test.py"],
        [sys.executable, "scripts/check_doc_budget.py"],
        [sys.executable, "-m", "unittest", "scripts/check_doc_budget_test.py"],
        [sys.executable, "scripts/llms_txt.py", "--check"],
        [sys.executable, "-m", "unittest", "scripts/llms_txt_test.py"],
        # The GitHub-anchor gate (contributor-pages DC-8): the site's
        # links into the three off-site pages are blob URLs now, and
        # the link lint above skips every `://` link — this gate
        # resolves them, file and heading, against the working tree.
        [sys.executable, "scripts/check_docs_links.py"],
        [sys.executable, "-m", "unittest", "scripts/check_docs_links_test.py"],
    ):
        out = subprocess.run(cmd, capture_output=True, text=True)
        if out.returncode:
            sys.stderr.write(out.stdout + out.stderr)
            raise SystemExit(out.returncode)

# rustdoc's warnings for the crate, as a diagnostic and never a gate: the
# message line of each warning with the file it points at. A move can break
# a doc link, and nothing else fails when it does. Prints nothing when
# rustdoc is clean; V=1 passes cargo's whole output through.
doc-links *args:
    #!/usr/bin/env bash
    if [ "${V:-0}" != "0" ]; then
        exec cargo doc --no-deps --document-private-items --locked -p {{name}} {{args}}
    fi
    out="$(mktemp)"
    if ! cargo doc --no-deps --document-private-items --locked -p {{name}} {{args}} >"$out" 2>&1; then
        cat "$out"
        rm -f "$out"
        exit 1
    fi
    grep -E '^(warning|error)(:|\[)|^ *--> ' "$out" | grep -v 'generated [0-9]* warning' || true
    rm -f "$out"

# The file-length cap, rustc's own number: tidy enforces
# `const LINES: usize = 3000` on the compiler tree, and this gate adopts it
# for dropterm/ (carried/ is vendored third-party code and is not
# measured). Files already over the cap are pinned in
# scripts/file-size-allowlist.txt at their length on adoption
# (2026-12-06 — docs/docs/research/rust-file-size-guidance.md): a pinned
# file may not grow, and its entry is deleted once the file drops back to
# the cap. The list can only shrink.
size-check:
    {{just_executable()}} quietly 'python3 scripts/check_file_size.py'
    {{just_executable()}} quietly 'python3 -m unittest scripts/check_file_size_test.py'

# Install the docs toolchain from the committed lockfile (DD3 of
# tasks/docs-docusaurus.md): the same shape as ext-deps — node 22 or
# later on PATH (it installs no Node), npm ci with scripts off, run
# through quietly so a green install is silent. The skip guard is not
# the docusaurus binary alone: every dependency declared in
# docs/package.json must be present under docs/node_modules too. A
# tree installed before a dependency was added satisfies a
# binary-only check forever, and the site then dies on the missing
# plugin (the 2026-12-05 docs-serve failure — the search plugin was
# in package.json but not in a months-old node_modules). npm ci
# rebuilds the whole tree from the lockfile, so the one pass it takes
# on staleness repairs any gap, not just the package that exposed it.
docs-install:
    #!/usr/bin/env bash
    set -euo pipefail
    version="$(node --version 2>/dev/null || true)"
    major="${version#v}"
    major="${major%%.*}"
    case "$major" in ''|*[!0-9]*) major=none ;; esac
    if [ "$major" = none ] || [ "$major" -lt 22 ]; then
        echo "docs: the docs toolchain needs node 22 or later on PATH (found: $major); it installs no Node" >&2
        exit 1
    fi
    stale=""
    for dep in $(node -p "const m = require('./docs/package.json'); Object.keys({...m.dependencies, ...m.devDependencies}).join(' ')"); do
        [ -d "docs/node_modules/$dep" ] || stale="$stale $dep"
    done
    if [ ! -x docs/node_modules/.bin/docusaurus ] || [ -n "$stale" ]; then
        {{just_executable()}} quietly 'npm ci --prefix docs --ignore-scripts --no-audit --no-fund'
    fi

# Live preview of the docs site: Docusaurus's dev server, live
# reload, serving under the site's base path. Runs docs-install first,
# so a missing or stale toolchain tree is repaired before the server
# starts, and the node gate rides along with it. The dev server never
# carries the search index — the search plugin generates it during a
# build — so its search bar warns; search works on the built site.
# Docusaurus moves to the next free port itself when the chosen one is
# busy and prints the URL it actually got.
docs-serve port='4000': docs-install
    #!/usr/bin/env bash
    set -euo pipefail
    echo "serving at http://127.0.0.1:{{port}}/dropterm/"
    cd "{{justfile_directory()}}/docs"
    exec ./node_modules/.bin/docusaurus start --port {{port}}

# Preview the site as built: one docs-build, then serve its static
# output. The dev server (docs-serve) never carries the search index —
# the search plugin generates it in a postBuild hook, so its search bar
# warns under `start` — and checking search, or anything the build
# itself produces (the client redirects, the porting record's
# overwritten pages), means serving the built site. docusaurus serve
# applies the /dropterm/ base path itself, so the URL is docs-serve's.
# --dir takes site-dir's absolute path because CARGO_TARGET_DIR can
# move the tree anywhere.
docs-preview port='4000': docs-build
    #!/usr/bin/env bash
    set -euo pipefail
    echo "serving at http://localhost:{{port}}/dropterm/"
    cd "{{justfile_directory()}}/docs"
    exec ./node_modules/.bin/docusaurus serve --port {{port}} --dir "{{site-dir}}/build"

# Fetch the latest GitHub release into docs/_data/release.json so a
# local `docs-serve` or the site-check states render real data. Needs
# the network; GitHub allows 60 unauthenticated API calls per hour per
# address, which a preview never approaches. Sends GITHUB_TOKEN when
# set. The file is gitignored — a committed copy would be a
# written-down version, the thing this module exists to avoid.
docs-release:
    {{just_executable()}} quietly 'python3 scripts/release_data.py'

# The docs build's output (docs-build, site-check). Under the cargo
# target dir on purpose: `just clean` removes it, and nothing the site
# build produces ever lands in the working tree.
site-dir := cargo-target-dir / 'site'

# Build one source directory to one output directory — the Docusaurus
# invocation `docs-build` and the download states (DL3) both call, so
# it exists once. Runs docs-install first, so the toolchain tree is
# present (and node-gated: 22 or later, no Node installed) before any
# build starts — for site-check's states, which hardlink-copy
# docs/node_modules into each state's source after docs-build returns,
# that order is what puts a real tree there to copy. Silent on
# success; a failure replays the build log.
[private]
docs-build-to source out: docs-install
    #!/usr/bin/env bash
    set -euo pipefail
    out_log="$(mktemp -d)"
    trap 'rm -rf "$out_log"' EXIT
    set +e
    build_ok=false
    {
        mkdir -p "{{out}}"
        cd "{{source}}"
        # Docusaurus 3.10's SSG worker threads fail intermittently
        # (a request racing the pool's teardown renders
        # `undefined.id`); one retry absorbs the flake without
        # masking a real failure — a broken site fails twice.
        for attempt in 1 2; do
            if "{{justfile_directory()}}/docs/node_modules/.bin/docusaurus" build --out-dir "{{out}}"; then
                build_ok=true
                break
            fi
            [ "$attempt" = 2 ] || echo "docs: the build failed once; retrying (Docusaurus SSG flake)"
        done
    } >"$out_log/build.log" 2>&1
    status=$?
    set -e
    if [ "$build_ok" != true ]; then
        cat "$out_log/build.log"
        exit "${status:-1}"
    fi

# Build the docs site once into target/site/build (DD-1: under the
# cargo target dir, where site-dir points, so nothing the build
# produces lands in the working tree). Docusaurus builds from the
# committed sources with the toolchain docs-install installed.
docs-build:
    {{just_executable()}} docs-build-to "{{justfile_directory()}}/docs" "{{site-dir}}/build"

# The site gate: build once, then assert on the OUTPUT — the gap
# `docs-check` leaves, since that gate lints markdown links, not
# layouts or built HTML — and run the platform detection's, the
# vendored icons', and the release normalizer's tests under their
# runners. The download states (DL3) each build a fresh copy of docs/
# with the state's release data written from its fixture (`--from`) or
# left absent, and run the generic checks plus the state's tagged ones
# over that build — the fixtures are saved payloads, nothing here
# touches the network. Its own recipe, not part of `just check`: that
# gate runs on machines without node, and the Pages workflow already
# builds the site on every pull request.
site-check: docs-build
    #!/usr/bin/env bash
    set -euo pipefail
    j="{{just_executable()}}"
    dir="{{justfile_directory()}}"
    site="{{site-dir}}"
    "$j" quietly "python3 scripts/site_check.py check {{site-dir}}/build"
    "$j" quietly "node --test scripts/download-script.test.cjs"
    "$j" quietly "node --test scripts/icon-names.test.cjs"
    "$j" quietly "python3 -m unittest scripts/release_data_test.py"
    for state in unsigned signed no-data; do
        root="$site/states/$state"
        rm -rf "$root"
        mkdir -p "$root/source"
        cp -R "$dir/docs/." "$root/source/"
        rm -rf "$root/source/_site" "$root/source/.jekyll-cache" "$root/source/.docusaurus" "$root/source/node_modules"
        # The toolchain must be a real tree inside the state's source:
        # Docusaurus resolves the preset from siteDir/node_modules, and
        # a symlink breaks SSG's module identity (every doc page loses
        # its route data). Hardlinks copy 481 MB instantly; the
        # webpack cache directory is unlinked from the copy so the
        # states' builds cannot write through into the site's cache.
        cp -al "$dir/docs/node_modules" "$root/source/node_modules"
        rm -rf "$root/source/node_modules/.cache"
        case "$state" in
            unsigned)
                python3 scripts/release_data.py --from scripts/fixtures/release-v0.3.1.json --out "$root/source/_data/release.json"
                ;;
            signed)
                python3 scripts/release_data.py --from scripts/fixtures/release-signed.json --out "$root/source/_data/release.json"
                ;;
            no-data)
                rm -f "$root/source/_data/release.json"
                ;;
        esac
        "$j" docs-build-to "$root/source" "$root/build"
        "$j" quietly "python3 scripts/site_check.py check '$root/build' --state $state --source '$root/source'"
    done

# Send a CLI action to the running instance, like a COSMIC keybind would:
# `just act toggle`, `just act new-tab --cwd /tmp`. Runs the dev launcher
# (`just dev-install`); the running instance parses the action itself, so
# the same verb drives a dev or a released instance.
act *args:
    {{dev-bin}} {{args}}

# Toggle the overlay (the default action of a bare launch).
toggle:
    {{dev-bin}} toggle

# Show the overlay without toggling.
show:
    {{dev-bin}} show

# Hide the overlay without toggling.
hide:
    {{dev-bin}} hide

# Open a new tab in the running instance, e.g.
# `just new-tab --cwd /tmp` or `just new-tab --cmd htop`.
new-tab *args:
    {{dev-bin}} new-tab {{args}}

# Release-build load caps: one cargo job = one rustc pinning a core
# through LLVM, and the `lto = true` release profile adds a link-time
# pass over the whole merged dependency graph — uncapped on a big
# machine that starves the desktop for the build's duration. The
# caps keep a release build gentle: few enough jobs to leave cores
# free, at the lowest scheduler priority so anything interactive
# preempts instantly. Override per invocation with the env vars —
# `DROPTERM_BUILD_JOBS=32 DROPTERM_BUILD_NICE=0 just build-release`
# is the old full-speed build.
build-jobs := env('DROPTERM_BUILD_JOBS', '8')
build-nice := env('DROPTERM_BUILD_NICE', '19')

# The prerequisite gate. The build recipes and `install` depend on it,
# and `just deps` runs it alone: it checks everything a build needs —
# the C toolchain, pkg-config, the pkg-config modules behind the
# system libraries (the union of the README's and CI's package
# lists), and cargo — and installs only what is missing, through the
# distro's package manager (apt/dnf/pacman/zypper) and, for Rust,
# rustup's minimal stable profile. On Windows (Git Bash/MSYS2) the
# graph's Windows half needs no pkg-config modules at all — gpui
# draws through DirectWrite and the windows-rs crates compile from
# the Win32 metadata — so the arm reduces to CI's windows job's own
# list, cargo and an MSVC C++ toolset, and verifies rather than
# installs: the Build Tools download is multi-gigabyte and its
# license is the human's to accept. Check-first on purpose: with
# everything present — the dev machine, CI (which declares its own
# build-deps), packaging chroots — the gate is a silent no-op that
# never touches sudo or the network. Two deliberate limits: `just`
# itself is out of scope (chicken and egg — it is already running),
# and the rustup bootstrap never runs as root — a root invocation
# (`sudo just install`, a `rootdir=` staging install) never runs
# cargo, and a toolchain installed under sudo would sit root-owned
# in /root where the user cannot update it; the user-side build
# recipes bootstrap it for themselves instead.
deps:
    #!/usr/bin/env bash
    # pipefail: the rustup bootstrap is a `curl | sh` pipeline — without
    # it, a dead curl hands sh an EOF, sh exits 0, and deps reports
    # success with cargo never installed.
    set -euo pipefail

    # The macOS arm (macos-build mb-5): no pkg-config modules, no
    # system libraries — the graph's mac half needs only Xcode's tools
    # (mb-1's audit: every direct dep compiled with nothing from
    # Homebrew). Verified, never installed: the CLT license and the
    # 800 MB Metal component download belong to the human. The floor
    # is 1.98 because gpui-pre-macos uses Option::map_or_default
    # (rust#138099), stable only since 1.98.
    if [ "$(uname -s)" = "Darwin" ]; then
        if ! command -v xcodebuild >/dev/null 2>&1; then
            echo "deps: Xcode Command Line Tools missing — run: xcode-select --install" >&2
            exit 1
        fi
        echo "deps: Xcode tools present ($(xcodebuild -version | head -n1))"
        # Check-first like the Linux package walk: the download is
        # ~800 MB, so it runs only when xcrun cannot find the metal
        # compiler the component provides.
        if ! xcrun --find metal >/dev/null 2>&1; then
            echo "deps: Metal Toolchain missing — downloading (gpui-pre-apple's build script compiles Metal shaders)"
            xcodebuild -downloadComponent MetalToolchain
        else
            echo "deps: Metal Toolchain present"
        fi
        min_rust="1.98.0"
        if command -v cargo >/dev/null 2>&1; then
            have="$(cargo --version | awk '{print $2}')"
            lowest="$(printf '%s\n%s\n' "$min_rust" "$have" | sort -V | head -n1)"
            if [ "$lowest" != "$min_rust" ]; then
                echo "deps: rustc $have is older than the macOS floor $min_rust — rustup update stable" >&2
                exit 1
            fi
        fi
    elif uname -s | grep -Eq '^(MINGW|MSYS|CYGWIN)'; then
        # The Windows arm (Git Bash/MSYS2 — WSL reports Linux and takes
        # the Linux arm, correctly: it builds the Linux binary). No
        # pkg-config modules to check (see the recipe comment above);
        # verify-and-instruct, never install.
        if ! command -v cl.exe >/dev/null 2>&1 \
            && ! command -v link.exe >/dev/null 2>&1; then
            # cl.exe/link.exe sit on PATH only inside a VS developer
            # prompt, so the machine-wide probe is vswhere (it ships
            # with every VS and Build Tools install), asked for
            # exactly the MSVC x86/x64 compiler component. A Build
            # Tools install without the C++ workload fails this and
            # gets the instruction, as it should.
            found=false
            for installer in \
                '/c/Program Files (x86)/Microsoft Visual Studio/Installer' \
                '/c/Program Files/Microsoft Visual Studio/Installer'; do
                if [ -x "$installer/vswhere.exe" ]; then
                    if "$installer/vswhere.exe" -latest -products '*' \
                        -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 \
                        -property installationPath >/dev/null 2>&1; then
                        found=true
                    fi
                    break
                fi
            done
            if [ "$found" != true ]; then
                echo "deps: no MSVC C++ toolset found — install the Build Tools, then re-run:" >&2
                echo 'deps:   winget install --id Microsoft.VisualStudio.2022.BuildTools --override "--quiet --wait --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"' >&2
                echo 'deps:   (or "Desktop development with C++" from https://visualstudio.microsoft.com/visual-cpp-build-tools/)' >&2
                exit 1
            fi
        fi
        if ! command -v cargo >/dev/null 2>&1 \
            && ! command -v rustup >/dev/null 2>&1; then
            # The shared rustup bootstrap below needs rustup itself,
            # and the curl|sh pipeline is not the supported install
            # route on Windows — a machine with neither gets the
            # instruction. With rustup present, the shared block does
            # the bootstrap (cargo lands in CARGO_HOME/bin, already
            # on PATH via the export above).
            echo "deps: cargo and rustup not found — install Rust, then re-run:" >&2
            echo "deps:   winget install Rustlang.Rustup   (or rustup-init.exe from https://rustup.rs)" >&2
            exit 1
        fi
        if command -v rustc >/dev/null 2>&1; then
            # The repo's Windows builds ride the MSVC triple (CI's
            # windows job, the release workflow); a gnu-host
            # toolchain links a runtime the shipped artifacts never
            # ride, so the gate names the switch instead of building.
            # Skipped while rustc is still absent — the shared block
            # bootstraps it, and the next run verifies.
            host="$(rustc -vV 2>/dev/null | sed -n 's/^host: //p')"
            case "$host" in
                *-windows-msvc) ;;
                *)
                    echo "deps: the Windows build targets x86_64-pc-windows-msvc, but rustc's host is '${host:-unknown}'" >&2
                    echo "deps:   rustup set default-host x86_64-pc-windows-msvc && rustup toolchain install stable --profile minimal" >&2
                    exit 1
                    ;;
            esac
        fi
    else
        # System side: each module is what the build asks pkg-config for,
        # and each maps to a -dev/-devel package in the lists below. The
        # two X11 modules differ in the first half only: no build script
        # asks pkg-config for them. GPUI's X11 backend links the libraries
        # by name instead (x11rb's `xcb`, the xkbcommon crate's
        # `xkbcommon-x11`, each a plain #[link]), so the gate looks for the
        # same -dev/-devel package by the .pc file it ships. A missing
        # pkg-config or cc means the whole toolchain package is needed,
        # not one module.
        missing=""
        if command -v pkg-config >/dev/null 2>&1; then
            for module in xkbcommon wayland-client fontconfig freetype2 expat xcb xkbcommon-x11; do
                pkg-config --exists "$module" 2>/dev/null || missing="$missing $module"
            done
        else
            missing=" pkg-config"
        fi
        command -v cc >/dev/null 2>&1 || missing="$missing cc"

        if [ -n "$missing" ]; then
            echo "deps: missing:$missing — installing via the system package manager"
            if [ "$(id -u)" -eq 0 ]; then
                sudo=""
            elif command -v sudo >/dev/null 2>&1; then
                sudo="sudo"
            else
                echo "deps: not root and sudo not found — install the above by hand and re-run" >&2
                exit 1
            fi
            # $sudo is deliberately unquoted: it must word-split away when
            # empty (already root).
            if command -v apt-get >/dev/null 2>&1; then
                $sudo apt-get update -qq
                $sudo apt-get install -y build-essential pkg-config \
                    libxkbcommon-dev libwayland-dev libfontconfig-dev \
                    libfreetype-dev libexpat1-dev libxcb1-dev libxkbcommon-x11-dev
            elif command -v dnf >/dev/null 2>&1; then
                $sudo dnf install -y gcc gcc-c++ make pkgconf-pkg-config \
                    libxkbcommon-devel wayland-devel fontconfig-devel \
                    freetype-devel expat-devel libxcb-devel libxkbcommon-x11-devel
            elif command -v pacman >/dev/null 2>&1; then
                $sudo pacman -S --needed --noconfirm base-devel pkgconf \
                    libxkbcommon wayland fontconfig freetype2 expat libxcb libxkbcommon-x11
            elif command -v zypper >/dev/null 2>&1; then
                $sudo zypper --non-interactive install gcc gcc-c++ make pkg-config \
                    libxkbcommon-devel wayland-devel fontconfig-devel \
                    freetype2-devel libexpat-devel libxcb-devel libxkbcommon-x11-devel
            else
                echo "deps: no supported package manager (apt-get, dnf, pacman, zypper)" >&2
                echo "deps: install the equivalents of:$missing and re-run" >&2
                exit 1
            fi
        fi
    fi

    # Rust side (never as root — see the recipe comment above).
    if [ "$(id -u)" -ne 0 ] && ! command -v cargo >/dev/null 2>&1; then
        echo "deps: cargo not found — installing Rust (rustup, stable, minimal profile)"
        if command -v rustup >/dev/null 2>&1; then
            rustup toolchain install stable --profile minimal
            rustup default stable
        else
            curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \
                | sh -s -- -y --profile minimal --default-toolchain stable
        fi
    fi

# Compiles with the debug profile.
build-debug *args: deps
    {{just_executable()}} quietly 'cargo build -p {{name}} {{args}}'

# Compiles with the release profile, throttled (see build-jobs).
build-release *args: deps
    {{just_executable()}} quietly 'nice -n {{build-nice}} cargo build -p {{name}} --release -j {{build-jobs}} {{args}}'

# The release artifact, in the shape `install` expects. Exists as one
# recipe so callers get the artifact without `build-release`'s own
# argument plumbing in the way.
build-all: build-release

# Vendored offline builds (the System76 release convention): `vendor`
# snapshots the whole dependency graph — including the git-pinned
# vte/alacritty forks — into vendor.tar together with the source-replacement
# config cargo vendor prints (a git dependency needs its own
# [source."url"] redirect, so the config cannot be hand-written). The
# working tree is cleaned afterward so dev builds keep using git deps.
vendor:
    #!/usr/bin/env bash
    set -euo pipefail
    mkdir -p .cargo
    # pipefail: a failed `cargo vendor` must not hide behind `head`'s
    # exit 0 and ship an incomplete vendor.tar as success. Its stderr
    # (the per-crate "Vendoring …" progress) is captured and replayed
    # only on failure.
    log="$(mktemp)"
    if cargo vendor --locked 2>"$log" | head -n -1 > .cargo/config.toml; then
        rm -f "$log"
    else
        status=$?
        cat "$log"
        rm -f "$log"
        exit "$status"
    fi
    echo 'directory = "vendor"' >> .cargo/config.toml
    tar -cf vendor.tar vendor .cargo/config.toml
    rm -rf vendor .cargo

# Extracts vendor/ and .cargo/config.toml from vendor.tar (see vendor).
vendor-extract:
    rm -rf vendor .cargo
    tar -xf vendor.tar

# Compiles the release artifact from vendor.tar, --frozen --offline:
# the proof that vendor.tar is a complete dependency snapshot.
build-vendored *args: vendor-extract (build-release '--frozen' '--offline' args)

# The raw debug-bin path (`cargo run`, release identity) — fenced
# like every other local launch of the app. cargo's build rides
# inside the scope too; a fence-killed build here means the cap was
# genuinely earning its keep.
run *args:
    systemd-run --user --scope --quiet -p MemoryMax={{dev-mem-max}} \
      -p MemoryHigh={{dev-mem-high}} -p MemorySwapMax=0 -- \
      cargo run {{args}}

# Installs the dev launcher at `~/.local/bin/dropterm-dev` — on
# Linux a fence-wrapping script (so EVERY launch of the dev identity
# — a COSMIC shortcut, the act recipes' cold starts, a manual run —
# rides the capped scope, not just the `just dev*` recipes), on
# macOS a plain exec wrapper at the same path, where no fence
# exists. The `-dev` name leaves an installed release's plain name
# untouched. Also seats the identity's platform data: the dev
# desktop file and both completions seats (Linux), or the `.Dev`
# completions seat under Application Support (macOS — there is no
# release install there for the walk to fall back to).
dev-install: (build-debug dev-identity-args) dev-image-install
    #!/usr/bin/env sh
    set -eu
    install -d {{dev-bin-dir}}
    # rm FIRST: an older launcher may be a symlink to the image, and
    # `cat >` through it would overwrite the BINARY with this script
    # (the 2026-11-18 recursion — every launch then exec'd the script
    # on itself). Removing before writing guarantees a regular file.
    rm -f {{dev-bin}}
    # The fence's defaults live in dev-launcher-prefix, baked as
    # literals (launch-time env override in the script); the quoted
    # heredoc keeps ${…} for the launcher itself while just
    # interpolates the prefix and the image path in.
    cat > {{dev-bin}} <<'EOF'
    #!/bin/sh
    {{dev-launcher-prefix}} "{{dev-image}}" "$@"
    EOF
    chmod 0755 {{dev-bin}}
    if [ "$(uname -s)" = "Darwin" ]; then
        # macOS: no desktop files, and no release install staged the
        # un-suffixed seat — the dev identity seats only its own.
        # Quoted: the path carries a space (Application Support).
        install -d "{{dev-mac-data-dir / (appid + '.Dev')}}"
        install -m0644 {{completions-extended-src}} "{{dev-mac-data-dir / (appid + '.Dev') / 'completions-extended.toml'}}"
    else
        install -d {{dev-data-dir / 'applications'}}
        sed -e 's/^Name=.*/Name=DropTerm (Dev)/' -e 's/^Exec=.*/Exec={{name}}-dev/' -e 's/^StartupWMClass=.*/StartupWMClass={{appid}}.Dev/' -e '/^MimeType=/d' -e '$a NoDisplay=true' {{desktop-src}} > {{dev-desktop}}
        # The installed extended tier for the dev identity: both seats,
        # so the .Dev walk's primary and its un-suffixed fallback both
        # find what a release install stages.
        install -Dm0644 {{completions-extended-src}} {{dev-data-dir / appid / 'completions-extended.toml'}}
        install -Dm0644 {{completions-extended-src}} {{dev-data-dir / (appid + '.Dev') / 'completions-extended.toml'}}
    fi

# Kill the running dev instance and restart on the dev image — under
# the memory fence on Linux: the systemd-run scope holds the
# instance and every PTY child it spawns, so a runaway dies at the
# cgroup, host untouched (macOS has no fence; the instance detaches
# the way the Linux scope detaches — dev-reload returns, the
# instance lives on — with its output captured under target/, the
# journal's stand-in). An installed release keeps running — the two
# identities coexist, each answering its own launcher.
dev-reload: (build-debug dev-identity-args) dev-image-install
    #!/usr/bin/env bash
    set -eu
    # || true: nothing running is the normal first-run shape.
    pkill -f '{{dev-kill-pattern}}' || true
    sleep 0.3
    if [ "$(uname -s)" = "Darwin" ]; then
        nohup "{{dev-image}}" > "{{cargo-target-dir / 'dropterm-dev.log'}}" 2>&1 &
    else
        systemd-run --user --scope --quiet -p MemoryMax={{dev-mem-max}} \
          -p MemoryHigh={{dev-mem-high}} -p MemorySwapMax=0 -- {{dev-image}}
    fi

# Build, install the launcher, and restart on the latest code in one step.
dev: dev-install dev-reload

# Rebuild and restart the overlay on every save under src/ (needs cargo-watch).
dev-watch:
    cargo watch -q -w src -w Cargo.toml -s 'just dev-reload'

# Removes the dev footprint — the launcher, and the platform's dev
# data: the dev terminal's desktop file plus both completions seats
# (Linux), or the `.Dev` completions seat under Application Support
# (macOS). The dev identity's config and session files
# (~/.config/io.github.l1br3_io.dropterm.Dev.ron,
# ~/.local/state/io.github.l1br3_io.dropterm.Dev/) stay
# behind for the user to keep or delete.
dev-uninstall:
    #!/usr/bin/env sh
    set -eu
    if [ "$(uname -s)" = "Darwin" ]; then
        rm -f {{dev-bin}}
        rm -rf "{{dev-mac-data-dir / (appid + '.Dev')}}"
    else
        rm -f {{dev-bin}} {{dev-desktop}}
        rm -rf {{dev-data-dir / appid}} {{dev-data-dir / (appid + '.Dev')}}
    fi

clean:
    cargo clean

# Stops any release instance still running a binary this justfile
# replaced or removed. A running process keeps its old inode alive
# after `install` overwrites the file — /proc/<pid>/exe then reads
# "<path> (deleted)", and the instance keeps serving the pre-install
# code until manually restarted (the stale-instance footgun). The
# exact-string exe check can never match the dev instance (its own
# image path); only genuinely replaced release processes stop. The
# next summon — keybind or `just act toggle` — starts the fresh
# binary. Running this standalone (`just stop-stale-release`) is the
# one-command restart after a manual binary swap.
stop-stale-release:
    #!/usr/bin/env sh
    # -e: a failed kill must abort before the success echo below — never
    # announce a stop that did not happen.
    set -eu
    for pid in $(pgrep -f '{{bin-dst}}' || true); do
        if [ "$(readlink /proc/"$pid"/exe 2>/dev/null)" = '{{bin-dst}} (deleted)' ]; then
            kill "$pid"
            echo "stopped stale release instance (pid $pid); the next summon starts the fresh binary"
        fi
    done

# Installs files (build both artifacts first: just build-all). Checks
# the build prerequisites first (see deps) — a no-op once they exist.
# Ends by stopping any instance still on the replaced binary, so what
# runs after an install is always the installed code. The GNOME Shell
# extension's seven files land under the uuid's directory, where the
# Shell reads them once per session: a login after the install, or an
# upgrade, is what makes it seen (README, Installing).
install: deps
    #!/usr/bin/env sh
    set -eu
    if [ "$(uname -s)" = "Darwin" ]; then
        # No desktop file, metainfo, icon, or Shell extension here:
        # each is a Linux desktop's. Never -D, either: macOS's install
        # is not verified to take it, so the directories come first
        # (the dev-install arm's form).
        install -d {{base-dir / 'bin'}}
        install -d {{completions-extended-dir}}
        install -m0755 {{bin-src}} {{bin-dst}}
        install -m0644 {{completions-extended-src}} {{completions-extended-dst}}
    else
        install -Dm0755 {{bin-src}} {{bin-dst}}
        install -Dm0644 {{desktop-src}} {{desktop-dst}}
        install -Dm0644 {{metainfo-src}} {{metainfo-dst}}
        install -Dm0644 {{icon-src}} {{icon-dst}}
        install -Dm0644 {{completions-extended-src}} {{completions-extended-dst}}
        install -Dm0644 {{ext-dir}}/extension.js {{ext-dst}}/extension.js
        install -Dm0644 {{ext-dir}}/app.js {{ext-dst}}/app.js
        install -Dm0644 {{ext-dir}}/window.js {{ext-dst}}/window.js
        install -Dm0644 {{ext-dir}}/slide.js {{ext-dst}}/slide.js
        install -Dm0644 {{ext-dir}}/geometry.js {{ext-dst}}/geometry.js
        install -Dm0644 {{ext-dir}}/contract.js {{ext-dst}}/contract.js
        install -Dm0644 {{ext-dir}}/metadata.json {{ext-dst}}/metadata.json
    fi
    {{just_executable()}} stop-stale-release

# Uninstalls installed files (and stops any instance left running
# the removed binary): the binary's own files, then the GNOME Shell
# extension's directory, and nothing else under the Shell's.
uninstall:
    rm -f {{bin-dst}} {{desktop-dst}} {{metainfo-dst}} {{icon-dst}}
    rm -rf {{completions-extended-dir}}
    rm -rf {{ext-dst}}
    @{{just_executable()}} stop-stale-release

# ── COSMIC validation VM ──
#
# Host-side plumbing for walking the manual checklist's runtime rows
# inside a clean Pop!_OS COSMIC VM (the item-5 evidence route; the
# full recipe lives at docs/docs/development.md#the-cosmic-validation-vm).
# Delegates to scripts/vm.sh — ported from cosmic-ext-airlock's CP4
# harness — which drives the guest through the QEMU guest agent (no
# SSH): `just vm-status` is the preflight doctor, `just vm-list` names
# the domains and their guest users, `just vm-help` the command
# reference. The default target is the sibling repo's existing
# PopOs24 domain on this host, but every recipe that acts on a VM
# takes the libvirt domain as an optional argument — `just vm-push
# OtherVm`, `just vm-exec 'pgrep -a cosmic-comp' OtherVm` — and the
# recipes that use the guest user take it right after the domain:
# `just vm-status OtherVm alice`. The variable forms still override
# per run: `VM_NAME=OtherVm VM_USER=alice just vm-push`, or `just
# vm-name=OtherVm vm-user=alice vm-push` (assignment before the
# recipe). BRIDGE_IP and PORT stay variables.
vm-name := env_var_or_default("VM_NAME", "PopOs24")
vm-user := env_var_or_default("VM_USER", "jpt")
# vm-push's tarball (vm-install's guest-side source, staged under the
# ignored target/), so neither the tarball nor the staging tree
# (target/vm-stage) ever shows up as untracked files.
vm-tarball := cargo-target-dir / 'dropterm-vm.tar.gz'

vm-help:
    scripts/vm.sh help

# The libvirt domains on this host — the targets the vm-* recipes
# accept (`just vm-push <domain>`) — with each domain's state and
# guest users (the candidates for VM_USER).
vm-list:
    VM_NAME={{vm-name}} VM_USER={{vm-user}} scripts/vm.sh list

vm-status vm=vm-name user=vm-user:
    VM_NAME={{vm}} VM_USER={{user}} scripts/vm.sh status

# Run a shell command in the guest as root, positionally (just's
# `cmd=value` form leaks the `cmd=` prefix into the value for
# space-carrying arguments), optionally naming the target domain:
# just vm-exec 'pgrep -a cosmic-comp' [domain]
vm-exec cmd vm=vm-name:
    VM_NAME={{vm}} scripts/vm.sh exec "{{cmd}}"

# Run it as the desktop user inside the session env (runtime dir, session
# bus, Wayland socket): just vm-exec-user 'dropterm toggle' [domain] [user]
vm-exec-user cmd vm=vm-name user=vm-user:
    VM_NAME={{vm}} VM_USER={{user}} scripts/vm.sh exec-user "{{cmd}}"

# Transfer a file into the guest (sha256 verified both sides)
vm-put file dest vm=vm-name user=vm-user:
    VM_NAME={{vm}} VM_USER={{user}} scripts/vm.sh put "{{file}}" "{{dest}}"

# Build the release artifact and ship the install payload: builds,
# stages the usr/ tree exactly as release CI does (release.yml runs
# `just rootdir=stage install` before tarring), tars it, and transfers
# the tarball into the guest (sha256 verified both sides by vm.sh put),
# leaving it at /root/dropterm-vm.tar.gz. Nothing the guest runs changes
# until `just vm-install`, which can then re-run the install half
# without rebuilding. Install and update are the same install: the
# tarball always overwrites the twelve files `install` stages (the
# binary's own five and the GNOME Shell extension's seven).
vm-push vm=vm-name user=vm-user:
    #!/usr/bin/env sh
    set -eu
    {{just_executable()}} build-all
    rm -rf {{cargo-target-dir / 'vm-stage'}} {{vm-tarball}}
    {{just_executable()}} rootdir='{{cargo-target-dir / 'vm-stage'}}' install
    tar -C {{cargo-target-dir / 'vm-stage'}} -czf {{vm-tarball}} usr
    VM_NAME={{vm}} VM_USER={{user}} scripts/vm.sh put {{vm-tarball}} /root/dropterm-vm.tar.gz
    echo "vm: pushed to {{vm}}; run: just vm-install {{vm}}"

# The guest-side half: unpacks the pushed tarball over / (--no-same-owner:
# the tarball records the host uid, and a root-side extract would chown
# /usr files to it), refreshes the desktop database, and stops anything
# still running a replaced binary — the guest-side half of
# stop-stale-release, since a warm process keeps its old inode.
# Installs whatever the last push to that domain left at /root. The
# stop matches an anchored full-command pattern: the `(^|/)…([ ]|$)`
# anchors keep the exec wrapper shells (name mid-command-line) and the
# pattern's own text out of the match. The next summon (keybind, CLI)
# runs this build; no relogin.
vm-install vm=vm-name:
    VM_NAME={{vm}} scripts/vm.sh exec 'test -f /root/dropterm-vm.tar.gz || { echo "vm: no pushed tarball in the guest — run: just vm-push {{vm}}" >&2; exit 1; }; tar -xzf /root/dropterm-vm.tar.gz -C / --no-same-owner && rm -f /root/dropterm-vm.tar.gz && { update-desktop-database /usr/share/applications 2>/dev/null || true; }'
    VM_NAME={{vm}} scripts/vm.sh exec 'pkill -f "(^|/){{name}}([ ]|$)" && echo "vm: stopped a running dropterm; the next summon runs this build" || echo "vm: no dropterm instance was running"'
    echo "vm: installed into {{vm}}; the next summon runs this build"

# Capture the VM's display (evidence screenshots)
vm-screenshot file vm=vm-name:
    VM_NAME={{vm}} scripts/vm.sh screenshot "{{file}}"

vm-snapshot name="checkpoint" vm=vm-name:
    VM_NAME={{vm}} scripts/vm.sh snapshot "{{name}}"

vm-restore name vm=vm-name:
    VM_NAME={{vm}} scripts/vm.sh restore "{{name}}"

# ── Release ──
#
# The release is one command and a push. The whole runbook lives at
# docs/docs/development.md#releasing.
#
# `just release X.Y.Z` cuts the release: it verifies the curated
# release edits (the releases.md section, both metainfo entries, the
# re-pointed install URLs — all written first, committed or left in
# the tree), bumps both crates' versions, refreshes Cargo.lock (the
# --locked recipes would otherwise fail), runs the full gate (`just
# check` plus the appstream validation CI enforces), commits
# everything as one release-hygiene commit (the v0.2.0 shape), and
# tags. It never pushes: the push IS the publish (release.yml fires
# on the tag), so it stays the maintainer's explicit act.
#
# The version may be given with or without the leading `v`. A failed
# gate leaves the version bumps uncommitted in the tree — fix, re-run.
release version:
    #!/usr/bin/env sh
    set -eu

    ver='{{version}}'
    ver="${ver#v}"
    echo "$ver" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+$' || {
        echo "release: version must be MAJOR.MINOR.PATCH, got '$ver'" >&2
        exit 1
    }

    branch="$(git rev-parse --abbrev-ref HEAD)"
    [ "$branch" = "main" ] || {
        echo "release: cut releases from main, currently on '$branch'" >&2
        exit 1
    }
    git rev-parse -q --verify "refs/tags/v$ver" >/dev/null && {
        echo "release: tag v$ver already exists" >&2
        exit 1
    }

    # Only release files may be in flight — anything else would ride
    # into the release commit silently. Untracked files are fine;
    # they are never added.
    bad=$(git diff --name-only HEAD | grep -v -E '^(dropterm/Cargo\.toml|Cargo\.lock|README\.md|docs/docs/releases.md|docs/docs/testing.md|res/[^/]+\.metainfo\.xml|gnome-extension/metadata\.json)$' || true)
    [ -z "$bad" ] || {
        echo "release: unrelated changes in the tree — commit or stash them first:" >&2
        echo "$bad" | sed 's/^/  /' >&2
        exit 1
    }

    old="$(sed -n 's/^version = "\(.*\)"$/\1/p' dropterm/Cargo.toml | head -n1)"
    [ "$ver" != "$old" ] || {
        echo "release: Cargo.toml already reads $ver" >&2
        exit 1
    }
    today="$(date +%Y-%m-%d)"

    # The curated pieces must already exist, in today's dated shape —
    # fail before touching anything so a half-release is never left
    # behind by missing notes.
    for f in {{metainfo-src}}; do
        grep -q "<release version=\"$ver\" date=\"$today\">" "$f" || {
            echo "release: $f carries no <release version=\"$ver\" date=\"$today\"> entry — write it first (docs/docs/development.md#releasing)" >&2
            exit 1
        }
    done
    grep -q "^## v$ver ($today)$" docs/docs/releases.md || {
        echo "release: docs/docs/releases.md carries no '## v$ver ($today)' section — write it first" >&2
        exit 1
    }
    # Every living download URL must already point at the new version.
    # releases.md keeps its history sections — excluded.
    stale=$(grep -rn --exclude-dir=_site 'l1br3-io/dropterm/releases/download/v[0-9]' README.md docs res 2>/dev/null \
        | grep -v "releases/download/v$ver/" | grep -v '^docs/docs/releases.md:' || true)
    [ -z "$stale" ] || {
        echo "release: stale release URLs still point elsewhere than v$ver:" >&2
        echo "$stale" | sed 's/^/  /' >&2
        exit 1
    }

    # The one package bumps (first `version =` line only — the
    # manifest carries dependency versions too), and the lock follows
    # so every --locked recipe keeps holding.
    sed -i "0,/^version = \"$old\"$/s//version = \"$ver\"/" dropterm/Cargo.toml
    [ "$(sed -n 's/^version = "\(.*\)"$/\1/p' dropterm/Cargo.toml | head -n1)" = "$ver" ] || {
        echo "release: dropterm/Cargo.toml's package version no longer reads $old — bump it by hand" >&2
        exit 1
    }
    # The GNOME Shell extension reports the crate's version to the Shell
    # (gnome-extension F1), so the two are bumped together: a pin holds
    # `version-name` to `Cargo.toml`, and an extension left on an older
    # version would have every DropTerm log the stale line forever.
    sed -i "s/\"version-name\": \"$old\"/\"version-name\": \"$ver\"/" gnome-extension/metadata.json
    grep -q "\"version-name\": \"$ver\"" gnome-extension/metadata.json || {
        echo "release: gnome-extension/metadata.json's version-name no longer reads $old — bump it by hand" >&2
        exit 1
    }
    cargo update -w
    cargo metadata --locked --format-version 1 >/dev/null

    # The gate: everything CI checks on a PR, plus the appstream
    # validation (skipped silently where appstreamcli is absent — CI
    # is the backstop).
    {{just_executable()}} check
    if command -v appstreamcli >/dev/null 2>&1; then
        appstreamcli validate --no-net {{metainfo-src}}
    fi

    git add dropterm/Cargo.toml Cargo.lock README.md \
        docs/docs/releases.md docs/docs/testing.md {{metainfo-src}} gnome-extension/metadata.json
    git commit -m "chore: release hygiene for v$ver — versions, release notes, install URLs"
    git tag -a "v$ver" -m "Release $ver"

    echo "v$ver committed and tagged. To publish:"
    echo "  git push origin main && git push origin v$ver"
    echo "release.yml then builds both arches + vendor.tar, guards tag == Cargo.toml, and publishes the GitHub release."
