#!/usr/bin/env bash
# The page runs under a policy of its own (`csp` in tauri.conf.json) that lets no style and no
# script be written into markup. The webview drops such an attribute without a word: every
# contact without a photo had the same colour for months, as the colour was a `style="…"`. So
# nothing in the page may be written that way. Set it on the element instead:
#   el.style.setProperty('--av-h', …)        el.onclick = …
set -euo pipefail
cd "${1:-$(dirname "$0")/..}"
src=clients/desktop/src
# (An attribute at the start of a line in markup that spans lines counts as well.)
bad=$(grep -nE "(^|[[:space:]\"'\`])(style|on(click|load|error|input|change|submit|focus|blur|key[a-z]+|mouse[a-z]+|pointer[a-z]+|touch[a-z]+))=[\"'\`\\\\]|setAttribute\(['\"](style|on[a-z]+)['\"]|<style|href=[\"']javascript:" \
  "$src"/js/*.js "$src/index.html" || true)
if [ -n "$bad" ]; then
  echo "The page's policy drops these without a word (set them on the element instead):"
  echo "$bad"
  exit 1
fi
echo "page policy: nothing written into markup that it would drop"
