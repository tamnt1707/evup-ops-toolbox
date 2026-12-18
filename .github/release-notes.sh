#!/bin/sh
# Print the CHANGELOG.md section of one version; fail when it is missing or empty.
awk -v head="## [$1]" '
  /^## \[/ { on = index($0, head) == 1; next }
  on { print; if (NF) seen = 1 }
  END { exit !seen }
' CHANGELOG.md || { echo "CHANGELOG.md has no section for version $1" >&2; exit 1; }
