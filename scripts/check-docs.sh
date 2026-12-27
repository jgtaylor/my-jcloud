#!/usr/bin/env bash
set -euo pipefail

fail=0

# 1. Keep STATUS.md short enough to rewrite wholesale
status_lines=$(wc -l < docs/STATUS.md)
if [ "$status_lines" -gt 100 ]; then
  echo "FAIL: docs/STATUS.md is $status_lines lines (limit: 100)"
  fail=1
fi

# 2. Prevent hardcoded test counts in top-level/reference docs (they always rot)
if grep -rnE '# [0-9]+ (tests|total)|[0-9]+/[0-9]+ (green|passing)' README.md docs/reference/MEDIA_CRATE.md; then
  echo "FAIL: hardcoded test count in README.md or MEDIA_CRATE.md (use 'cargo test --workspace' without counts)"
  fail=1
fi

# 3. Verify every reference/ and active planning/ doc is listed in docs/README.md
for f in docs/reference/*.md docs/planning/*.md; do
  base=$(basename "$f")
  if ! grep -qF "$base" docs/README.md; then
    echo "FAIL: $f is missing from docs/README.md"
    fail=1
  fi
done

exit "$fail"
