#!/usr/bin/env bash
set -euo pipefail

readonly script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
readonly repo_root=$(cd -- "$script_dir/.." && pwd -P)
ARCHIFY="${ARCHIFY:-$HOME/.agents/skills/archify}"

if [[ ! -f "$ARCHIFY/bin/archify.mjs" ]]; then
    echo "error: archify CLI not found at $ARCHIFY/bin/archify.mjs (set ARCHIFY=...)" >&2
    exit 1
fi

if [[ -z "${ARCHIFY_CHROME:-}" ]] && ! command -v google-chrome >/dev/null 2>&1 && ! command -v chromium >/dev/null 2>&1 && ! command -v chromium-browser >/dev/null 2>&1; then
    for candidate in \
        "$HOME"/.cache/ms-playwright/chromium-*/chrome-linux64/chrome \
        "$HOME"/.cache/ms-playwright/chromium_headless_shell-*/chrome-headless-shell-linux64/chrome-headless-shell; do
        if [[ -x "$candidate" ]]; then
            export ARCHIFY_CHROME="$candidate"
        fi
    done
fi

tmp_dir=$(mktemp -d)
cleanup() {
    rm -rf -- "${tmp_dir:?}" "${repo_root:?}/.archify"
}
trap cleanup EXIT

cd "$repo_root"

node "$ARCHIFY/bin/archify.mjs" finalize architecture \
    assets/readme/source/how-it-works.json \
    "$tmp_dir/how-it-works.html" \
    --repo-root . --quality showcase --json

node "$ARCHIFY/bin/archify.mjs" finalize dataflow \
    assets/architecture/source/collection-pipeline.json \
    "$tmp_dir/collection-pipeline.html" \
    --repo-root . --quality showcase --json

mkdir -p assets/readme assets/architecture
rm -f -- \
    assets/readme/how-it-works-light.svg \
    assets/readme/how-it-works-dark.svg \
    assets/architecture/collection-pipeline-light.svg \
    assets/architecture/collection-pipeline-dark.svg

node "$ARCHIFY/bin/export-svg.mjs" "$tmp_dir/how-it-works.html" assets/readme/how-it-works-light.svg light
node "$ARCHIFY/bin/export-svg.mjs" "$tmp_dir/how-it-works.html" assets/readme/how-it-works-dark.svg dark
node "$ARCHIFY/bin/export-svg.mjs" "$tmp_dir/collection-pipeline.html" assets/architecture/collection-pipeline-light.svg light
node "$ARCHIFY/bin/export-svg.mjs" "$tmp_dir/collection-pipeline.html" assets/architecture/collection-pipeline-dark.svg dark
