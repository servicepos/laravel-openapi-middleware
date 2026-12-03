#!/bin/sh
# Benchmarks the extension against the last pure-PHP version of the middleware on the Customers 1st
# API spec, and writes bench/results/: results.svg (chart), results.md (table) and results.json.
#
# Run it from the repository root in the dev image (it needs the extension, Composer and Python):
#   docker build -t openapi-validation-dev .
#   docker run --rm -v "$PWD":/app openapi-validation-dev composer bench
#
# Environment:
#   SPEC      URL or path of the spec (default: https://api-docs.c1st.com/spec.json)
#   BASELINE  git revision of the pure-PHP middleware (default: bc028db, the last one before the rewrite)
set -eu
cd "$(dirname "$0")/.."

WORK=bench/.work
OUT=bench/results
SPEC=${SPEC:-https://api-docs.c1st.com/spec.json}
BASELINE=${BASELINE:-bc028db}
PHP="php -d opcache.enable_cli=1 -d opcache.file_update_protection=0 -d memory_limit=1G"
mkdir -p "$WORK" "$OUT"

echo "Building the extension"
cargo build --quiet --release --manifest-path ext/Cargo.toml
if ! php -m | grep -qx openapi_validation; then
    echo "The openapi_validation extension is not loaded: enable ext/target/release/libopenapi_validation.so in php.ini" >&2
    exit 1
fi
[ -f vendor/autoload.php ] || composer install --quiet --no-progress

if [ "$(cat "$WORK/baseline/REVISION" 2>/dev/null)" != "$BASELINE" ] || [ ! -f "$WORK/baseline/vendor/autoload.php" ]; then
    echo "Installing the baseline middleware ($BASELINE)"
    rm -rf bench/.work/baseline
    mkdir -p "$WORK/baseline"
    git -c safe.directory="$(pwd)" archive "$BASELINE" | tar -x -C "$WORK/baseline"
    composer install --quiet --no-progress --no-dev --working-dir="$WORK/baseline"
    echo "$BASELINE" > "$WORK/baseline/REVISION"
fi

echo "Fetching the spec ($SPEC)"
case "$SPEC" in
    http://* | https://*) curl -sSfL "$SPEC" -o "$WORK/spec.json" ;;
    *) cp "$SPEC" "$WORK/spec.json" ;;
esac
python3 bench/scenarios.py "$WORK/spec.json" "$WORK/scenarios.json"

# Only operations both implementations accept are timed: the generator cannot satisfy every schema
for impl in baseline extension; do
    autoload=vendor/autoload.php
    [ "$impl" = baseline ] && autoload=$WORK/baseline/vendor/autoload.php
    $PHP bench/bench.php "$autoload" "$impl" "$WORK/spec.json" "$WORK/scenarios.json" check > "$WORK/accepted-$impl.json"
done
python3 - "$WORK" <<'PY'
import json, sys
work = sys.argv[1]
baseline, extension = (json.load(open(f"{work}/accepted-{i}.json")) for i in ("baseline", "extension"))
both = [name for name in baseline if name in extension]
json.dump(both, open(f"{work}/names.json", "w"))
print(f"{len(both)} operations accepted by both ({len(baseline)} by the baseline, {len(extension)} by the extension)")
PY

: > "$WORK/raw.jsonl"
for impl in baseline extension; do
    echo "Timing the $impl"
    autoload=vendor/autoload.php
    [ "$impl" = baseline ] && autoload=$WORK/baseline/vendor/autoload.php
    $PHP bench/bench.php "$autoload" "$impl" "$WORK/spec.json" "$WORK/scenarios.json" "$WORK/names.json" >> "$WORK/raw.jsonl"
done

note="PHP $(php -r 'echo PHP_MAJOR_VERSION . "." . PHP_MINOR_VERSION;') with opcache, $(uname -m), $(date +%Y-%m-%d)"
python3 bench/chart.py "$WORK/raw.jsonl" "$OUT" "$note"
echo "Wrote $OUT/results.svg, $OUT/results.md and $OUT/results.json"
