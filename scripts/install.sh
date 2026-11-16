#!/usr/bin/env bash
# Builds the release app, installs Kaleido.app into /Applications (or $APP_DIR), then deletes the
# release build output to give the disk space back. macOS only.
# Needs cargo-packager (`cargo install cargo-packager --locked --version 0.11.8`).
#
#   scripts/install.sh              # build, install, delete target/release
#   scripts/install.sh --clean-all  # same, but delete the whole target directory (debug builds too)
set -euo pipefail
cd "$(dirname "$0")/.."

clean_all=false
for arg in "$@"; do
    case "$arg" in
        --clean-all) clean_all=true ;;
        *) echo "unknown option: $arg" >&2; exit 2 ;;
    esac
done

if [[ "$(uname -s)" != "Darwin" ]]; then
    echo "this script installs the macOS app bundle; see README.md for other platforms" >&2
    exit 1
fi
if ! cargo packager --version >/dev/null 2>&1; then
    echo "cargo-packager is missing: cargo install cargo-packager --locked --version 0.11.8" >&2
    exit 1
fi

app_dir="${APP_DIR:-/Applications}"
bundle="target/release/Kaleido.app"
dest="$app_dir/Kaleido.app"

cargo build --release --locked
cargo packager --release --formats app

if [[ ! -x "$bundle/Contents/MacOS/kaleido" ]]; then
    echo "packaging did not produce $bundle" >&2
    exit 1
fi

# Copied next to the old bundle first, so a failed copy never leaves a half-installed app.
rm -rf "$dest.new"
ditto "$bundle" "$dest.new"
rm -rf "$dest"
mv "$dest.new" "$dest"
echo "installed $dest"

# Only after the install succeeded: a failed run keeps the build cache for the next attempt.
before=$(du -sk target | cut -f1)
if $clean_all; then
    cargo clean
else
    cargo clean --release
fi
after=$(du -sk target 2>/dev/null | cut -f1 || true)
echo "freed $(( (before - ${after:-0}) / 1024 )) MB from target/"

if pgrep -qf "$dest/Contents/MacOS/kaleido"; then
    echo "Kaleido is running: quit and reopen it to use the new build"
fi
