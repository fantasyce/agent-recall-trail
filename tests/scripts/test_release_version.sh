#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$repo_root"
art_bin="${ART_BIN:-target/debug/art}"

cargo metadata --format-version 1 --no-deps \
  | jq -e 'all(.packages[]; .version == "2.0.0")' >/dev/null
test "$($art_bin --version)" = 'art 2.0.0'
jq -e '.name == "agent-recall-trail" and .version == "2.0.0"' \
  plugin/agent-recall-trail/.codex-plugin/plugin.json >/dev/null
rg -q 'Space-First' README.md
rg -q 'art_playbook' README.md
rg -q 'art prefetch' README.md
rg -q 'migrate-v2' README.md
rg -q 'no_automatic_capture' README.md

echo 'release version contract passed'
