#!/usr/bin/env bash
# Download Craft of Exile's beta simulator (scripts + game data) into
# reference/coe-beta/<data version>/ as a source of truth to compare our engine
# against. This is Craft of Exile's code: it's kept locally (git-ignored), never
# committed or redistributed. Re-run after Craft of Exile updates.
set -euo pipefail
cd "$(dirname "$0")/.."
BASE="https://beta.craftofexile.com"
UA="Mozilla/5.0"
tmp=$(mktemp -d)
curl -fsSL -A "$UA" "$BASE/?game=poe1" -o "$tmp/index.html"
data=$(grep -oE 'json/poe1/[^"?]+/data\.json' "$tmp/index.html" | head -1)
[ -n "$data" ] || { echo "could not find the poe1 data file in the beta page" >&2; exit 1; }
ver=$(echo "$data" | cut -d/ -f3)
out="reference/coe-beta/$ver"
mkdir -p "$out"
cp "$tmp/index.html" "$out/index.html"
get() { curl -fsSL -A "$UA" "$BASE/$1" -o "$out/$2"; echo "  $2"; }
echo "Craft of Exile beta, game data $ver -> $out"
get "$data" data.js
get "json/poe1/$ver/localization/english.json" localization_poe1.js
get "json/poe1/$ver/prices.json" prices.js
get "json/settings.json" settings.json
get "json/localization/english.json" localization.js
get "packages/files/package_poe1.js" package_poe1.js
get "packages/files/package_worker_simulator_processor_poe1.js" worker_simulator_poe1.js
get "packages/files/package_worker_calculator_processor_poe1.js" worker_calculator_poe1.js
date -u +%Y-%m-%dT%H:%M:%SZ > "$out/fetched_at"
ln -sfn "$ver" reference/coe-beta/current
rm -rf "$tmp"
echo "done (reference/coe-beta/current -> $ver)"
