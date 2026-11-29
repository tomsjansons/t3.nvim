#!/bin/sh
# A stand-in `t3code-nvim` for the Neovim tests: logs its arguments to $FAKE_T3CODE_NVIM_LOG and answers
# `serve --print-version` with $FAKE_T3CODE_NVIM_VERSION. `serve --detach` does nothing else: the test
# sees the log line and starts its in-process fake daemon.
[ -n "$FAKE_T3CODE_NVIM_LOG" ] && echo "$*" >> "$FAKE_T3CODE_NVIM_LOG"
if [ "$1 $2" = "serve --print-version" ]; then echo "${FAKE_T3CODE_NVIM_VERSION:-0.2.0+100}"; fi
exit 0
