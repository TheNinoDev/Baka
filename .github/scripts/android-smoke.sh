#!/usr/bin/env bash
# Smoke test for the Android package. Runs inside the emulator runner, which
# executes its `script` input line by line; this file keeps the real test in
# one bash process.
set -euo pipefail

apk="crates/baka-desktop/gen/android/app/build/outputs/apk/universal/debug/app-universal-debug.apk"
test -f "$apk"
adb install -r "$apk"
adb shell am start -W -n dev.theninodev.baka/.MainActivity

# The activity loads the workspace from the loopback server in the same
# process. The WebView debug socket only exists once a page is live, so a
# title and a http://127.0.0.1 URL prove the server started, served the bundle
# and the WebView parsed it.
ready=0
adb forward --remove tcp:9222 > /dev/null 2>&1 || true
for _ in $(seq 1 90); do
  pid="$(adb shell pidof dev.theninodev.baka | tr -d '\r' || true)"
  socket="webview_devtools_remote_$pid"
  if [ -n "$pid" ] \
    && adb shell cat /proc/net/unix 2>/dev/null | grep -q "$socket" \
    && adb forward tcp:9222 "localabstract:$socket" > /dev/null 2>&1 \
    && curl -fsS --max-time 5 http://127.0.0.1:9222/json > /tmp/devtools.json; then
    ready=1
    break
  fi
  sleep 2
done

adb exec-out screencap -p > android-smoke.png
adb logcat -d > android-logcat.txt
adb shell cat /proc/net/unix 2>/dev/null | grep webview_devtools > android-sockets.txt || true
cat /tmp/devtools.json || true
test "$ready" = "1"

python3 - <<'PY'
import json
import sys

with open("/tmp/devtools.json", encoding="utf-8") as handle:
    targets = json.load(handle)
pages = [target for target in targets if target.get("type") == "page"]
if not pages:
    sys.exit(f"no WebView page targets: {targets}")
page = pages[0]
print(page.get("title"), page.get("url"))
if not page.get("url", "").startswith("http://127.0.0.1:"):
    sys.exit(f"unexpected workspace URL: {page.get('url')}")
if "BAKA" not in page.get("title", ""):
    sys.exit(f"unexpected page title: {page.get('title')}")
PY

if adb logcat -d | grep -E "FATAL EXCEPTION|AndroidRuntime.*FATAL|RustStdoutStderr.*panicked" > /tmp/crash.txt; then
  cat /tmp/crash.txt
  exit 1
fi
