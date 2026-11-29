#!/bin/sh
# Neovim client tests: each tests/nvim/test_*.lua runs in its own headless Neovim
# (`nvim --headless -u NONE -l`), against an in-process fake daemon (fake_daemon.lua) or, for
# test_e2e.lua, the real `t3code-nvim serve` with a fake T3 (the t3code-nvim-mcp `fake_server` example).
#
#   tests/nvim/run.sh               build what the e2e test needs, then run every test file
#   tests/nvim/run.sh test_chat     run one file (no build unless it is test_e2e)
#   T3CODE_NVIM_NO_BUILD=1 …        use target/debug as it is
#
# Needs nvim 0.10+ (0.12+ for nvim_ui_send in real use) and, for e2e, cargo.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
files=${1:-}
if [ -z "$files" ]; then
  files=$(cd "$here" && ls test_*.lua)
else
  files="${files%.lua}.lua"
fi

case "$files" in
  *test_e2e*)
    if [ -z "${T3CODE_NVIM_NO_BUILD:-}" ]; then
      (cd "$root" && cargo build -q -p t3code-nvim && cargo build -q -p t3code-nvim-mcp --example fake_server --features fake)
    fi
    export T3CODE_NVIM_E2E_BIN="$root/target/debug/t3code-nvim"
    export T3CODE_NVIM_E2E_FAKE="$root/target/debug/examples/fake_server"
    ;;
esac

# keep the tests' version cache and state out of the user's
tmp=$(mktemp -d /tmp/t3nn-run.XXXXXX)
trap 'rm -rf "$tmp"' EXIT
export XDG_CACHE_HOME="$tmp/cache" XDG_STATE_HOME="$tmp/state" XDG_DATA_HOME="$tmp/data"
unset T3CODE_NVIM_SOCKET T3CODE_NVIM_ROLE ZELLIJ ZELLIJ_SESSION_NAME ZELLIJ_PANE_ID || true

failed=0
for f in $files; do
  echo "== $f"
  if ! (cd "$root" && timeout 180 nvim --headless -u NONE -l "tests/nvim/$f"); then
    failed=1
  fi
done
exit $failed
