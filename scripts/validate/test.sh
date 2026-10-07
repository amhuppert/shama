#!/usr/bin/env bash
set -euo pipefail
export CARGO_BUILD_JOBS=2 CARGO_TERM_COLOR=never RUST_TEST_THREADS=2
if [ "$(uname -s)" = Darwin ]; then
  export SDKROOT="$(xcrun --show-sdk-path)"
  export CFLAGS="-isysroot $SDKROOT" CXXFLAGS="-isysroot $SDKROOT"
fi
log=$(mktemp)
trap 'rm -f "$log"' EXIT
run() { if cargo test --locked -j 2 "$@" >"$log" 2>&1; then rg "^test result:" "$log"; else mkdir -p .cc/temp/validation; cp "$log" .cc/temp/validation/test.log; echo "Test failed; full output: .cc/temp/validation/test.log" >&2; tail -n 160 "$log" >&2; return 1; fi; }
if [ "$#" -eq 0 ]; then
  run
else
  for path in "$@"; do
    [ -f "$path" ] || { echo "Expected a test source file: $path" >&2; exit 2; }
    case "$path" in
      tests/*.rs) name=${path#tests/}; run --test "${name%.rs}" ;;
      src/main.rs) run --bin shama ;;
      src/lib.rs) run --lib ;;
      src/*.rs)
        name=${path#src/}; name=${name%.rs}; name=${name%/mod}; name=${name//\//::}
        run --lib "${name}::" ;;
      *) echo "Unsupported test source: $path" >&2; exit 2 ;;
    esac
  done
fi
