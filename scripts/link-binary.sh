#!/usr/bin/env bash
# Link the cubrid-ci that `cargo install` wrote into ~/.local/bin, which is on
# the PATH of agent shells that omit ~/.cargo/bin.
set -euo pipefail

readonly binary="${CARGO_INSTALL_ROOT:-${CARGO_HOME:-$HOME/.cargo}}/bin/cubrid-ci"
readonly link="$HOME/.local/bin/cubrid-ci"

if [ ! -x "$binary" ]; then
    printf 'error: %s is missing; run cargo install first\n' "$binary" >&2
    exit 1
fi
if [ -e "$link" ] && [ ! -L "$link" ]; then
    printf 'error: %s is not a symlink; move it away and rerun\n' "$link" >&2
    exit 1
fi
mkdir -p "$(dirname -- "$link")"
ln -sfn "$binary" "$link"
"$link" --version
