#!/usr/bin/env bash
set -euo pipefail
export CARGO_BUILD_JOBS=2 CARGO_TERM_COLOR=never
if [ "$(uname -s)" = Darwin ]; then
  export SDKROOT="$(xcrun --show-sdk-path)"
  export CFLAGS="-isysroot $SDKROOT" CXXFLAGS="-isysroot $SDKROOT"
fi
log=$(mktemp)
trap 'rm -f "$log"' EXIT
if cargo clippy --locked -j 2 --all-targets -- -D warnings >"$log" 2>&1; then :; else mkdir -p .cc/temp/validation; cp "$log" .cc/temp/validation/check.log; echo "Check failed; full output: .cc/temp/validation/check.log" >&2; tail -n 160 "$log" >&2; exit 1; fi
