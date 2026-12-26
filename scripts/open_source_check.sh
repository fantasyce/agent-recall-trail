#!/usr/bin/env bash
set -euo pipefail
repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
for f in README.md LICENSE SECURITY.md CONTRIBUTING.md CHANGELOG.md SUPPORT.md THIRD_PARTY_NOTICES.md; do
  [[ -s "$repo/$f" ]] || { echo "missing public file: $f" >&2; exit 1; }
done
for word in 'Space-First' 'Antigravity' 'Codex' 'DSH'; do
  rg -F -q "$word" "$repo/README.md" && rg -F -q "$word" "$repo/site/index.html" || { echo "missing keyword: $word" >&2; exit 1; }
done
if git -C "$repo" grep -n -E -I '/Users/[^/]+/' -- . ':(exclude)scripts/open_source_check.sh'; then
  echo 'private absolute path found' >&2
  exit 1
fi
if git -C "$repo" grep -n -E -I 'BEGIN (RSA |OPENSSH |EC )?PRIVATE KEY|AKIA[0-9A-Z]{16}|gh[pousr]_[A-Za-z0-9]{20,}' -- . \
  ':(exclude)scripts/open_source_check.sh' \
  ':(exclude,glob)docs/specs/**' \
  ':(exclude)crates/art-core/src/safety.rs' \
  ':(exclude)crates/art-store/tests/store_contracts.rs' \
  ':(exclude)crates/art-store/tests/fixtures/bilingual_benchmark.json'; then
  echo 'credential-like content found' >&2
  exit 1
fi
bash "$repo/tests/scripts/independence-scan.sh"
bash "$repo/scripts/test_site.sh"
bash "$repo/scripts/test_launch_surface.sh"
echo 'OPEN_SOURCE_CHECK=PASS'
