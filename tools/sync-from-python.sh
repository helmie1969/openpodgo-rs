#!/usr/bin/env bash
# Sync shared data from a local checkout of the Python reference implementation
# (openpodgo, https://github.com/agarat/openpodgo) and regenerate the golden
# files for the parity tests.
#
#   tools/sync-from-python.sh /path/to/openpodgo
#
# Copies:
#   src/openpodgo/data/{models,controls,icon_map}.json  -> data/
#   src/openpodgo/ui/placeholder_assets/                 -> assets/placeholder/
#   tests/fixtures/                                      -> tests/fixtures/
# then runs tools/gen_golden.py against the Python package of that checkout.
# Review the result with `git diff` and `cargo test --workspace`.
set -euo pipefail

if [[ $# -ne 1 || ! -d "$1/src/openpodgo" ]]; then
    echo "usage: $0 /path/to/openpodgo   (checkout of the Python project)" >&2
    exit 1
fi

PY_REPO="$(cd "$1" && pwd)"
HERE="$(cd "$(dirname "$0")/.." && pwd)"

echo "syncing from $PY_REPO ($(git -C "$PY_REPO" rev-parse --short HEAD 2>/dev/null || echo 'no git'))"

cp "$PY_REPO"/src/openpodgo/data/{models,controls,icon_map}.json "$HERE/data/"
rsync -a --delete --exclude '__pycache__' \
    "$PY_REPO/src/openpodgo/ui/placeholder_assets/" "$HERE/assets/placeholder/"
rsync -a --delete "$PY_REPO/tests/fixtures/" "$HERE/tests/fixtures/"

# Prefer the checkout's virtualenv (has msgpack etc.), else the system python.
PYTHON="python3"
[[ -x "$PY_REPO/.venv/bin/python" ]] && PYTHON="$PY_REPO/.venv/bin/python"
PYTHONPATH="$PY_REPO/src" "$PYTHON" "$HERE/tools/gen_golden.py"

echo "done — now run: cargo test --workspace && git diff --stat"
