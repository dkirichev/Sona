#!/usr/bin/env bash
# Has everything in the packages a license text, and is the app's list of them up to date?
# Then the check itself: it has to stop at a dependency nobody named a text for, at an old
# list, and at a library in an APK that is in no list.
#
#   ./scripts/test-licenses.sh
#
# Needs the crates' sources (cargo fetch, or any build) and no network.
set -euo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
T="$(mktemp -d)"
trap 'rm -rf "$T"' EXIT
fail() { echo "FAIL: $*" >&2; [ ! -f "$T/log" ] || cat "$T/log" >&2; exit 1; }
export PYTHONDONTWRITEBYTECODE=1

python3 "$REPO/packaging/licenses/collect.py" --check

# The same tree, but for a list and a parts.toml of its own.
W="$T/tree"
mkdir -p "$W/packaging" "$W/clients/desktop/src"
ln -s "$REPO/LICENSE" "$W/LICENSE"
ln -s "$REPO/clients/desktop/src-tauri" "$W/clients/desktop/src-tauri"
cp -r "$REPO/packaging/licenses" "$W/packaging/licenses"
LIST="$W/clients/desktop/src/licenses.json" PARTS="$W/packaging/licenses/parts.toml"
cp "$REPO/clients/desktop/src/licenses.json" "$LIST"
collect() { python3 "$W/packaging/licenses/collect.py" "$@" >"$T/log" 2>&1; }
refuses() { # refuses <what it says> <arguments>
  local says="$1"; shift
  if collect "$@"; then fail "accepted: $says"; fi
  grep -qF -- "$says" "$T/log" || fail "does not say '$says'"
}
collect --check || fail "a copy of the tree"

sed -i 's/"realfft"/"realfft-of-yesterday"/' "$PARTS"
refuses "crates that are not in the build any more: realfft-of-yesterday" --check
python3 - "$PARTS" <<'PY'
import re, sys
text = open(sys.argv[1]).read()
open(sys.argv[1], "w").write(re.sub(r'\[\[crate\]\]\nnames = \["realfft-of-yesterday"\]\n.*\n.*\n', "", text))
PY
refuses "realfft 3" --check
cp "$REPO/packaging/licenses/parts.toml" "$PARTS"
sed -i 's/texts = \["ijg.txt", "jsimd.txt"\]/texts = ["ijg.txt"]/' "$PARTS"
refuses "mozjpeg-sys is under IJG AND Zlib AND BSD-3-Clause, and its texts lack: Zlib" --check
cp "$REPO/packaging/licenses/parts.toml" "$PARTS"
echo "ok: a crate without a text is refused"

sed -i '/^{"name": "serde_json"/s/"version": "[^"]*"/"version": "0.0.1"/' "$LIST"
refuses "serde_json 0.0.1" --check
cp "$REPO/clients/desktop/src/licenses.json" "$LIST"
echo "ok: an old list is refused"

apk() { # apk <file> <entry...>
  python3 -c 'import sys, zipfile
with zipfile.ZipFile(sys.argv[1], "w") as z:
    for name in sys.argv[2:]: z.writestr(name, "")' "$@"
}
known=(META-INF/androidx.core_core.version kotlin/kotlin.kotlin_builtins firebase-encoders.properties \
  play-services-base.properties lib/arm64-v8a/libc++_shared.so classes.dex)
apk "$T/a.apk" "${known[@]}"; collect --check-apk "$T/a.apk" || fail "an APK of known libraries"
apk "$T/b.apk" "${known[@]}" META-INF/org.example_ads.version; refuses "org.example_ads" --check-apk "$T/b.apk"
apk "$T/c.apk" "${known[@]}" lib/arm64-v8a/libother.so; refuses "libother.so" --check-apk "$T/c.apk"
echo "ok: an unnamed library in an APK is refused"

for system in linux windows android; do
  collect --text $system || fail "--text $system"
  for part in "TRACER" "Copyright 2021 Min Seok" "ring 0" "Skype Limited" "GNU GENERAL PUBLIC LICENSE"; do
    grep -qF -- "$part" "$T/log" || fail "the text for $system lacks: $part"
  done
done
echo "ok: each package's text has what is in all of them"
