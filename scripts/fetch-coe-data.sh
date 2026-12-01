#!/usr/bin/env bash
# Download Craft of Exile's data file (mod/base ids), needed to import
# Craft of Exile simulator exports. Re-run after game patches.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p coe-data
curl -fsSL -A "Mozilla/5.0" "https://www.craftofexile.com/json/data/main/poec_data.json" -o coe-data/poec_data.json.tmp
mv coe-data/poec_data.json.tmp coe-data/poec_data.json
echo "saved coe-data/poec_data.json ($(du -h coe-data/poec_data.json | cut -f1))"
