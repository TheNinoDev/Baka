#!/usr/bin/env bash
# Smoke test for the Android package. Runs inside the emulator runner, which
# executes its `script` input line by line; this file keeps the real test in
# one bash process.
set -euo pipefail

apk="crates/baka-desktop/gen/android/app/build/outputs/apk/universal/debug/app-universal-debug.apk"
test -f "$apk"
adb install -r "$apk"
adb shell am start -W -n dev.theninodev.baka/.MainActivity

# Wait for the WebView DevTools socket, then forward it to the host. The socket
# only exists once the activity created its WebView.
adb forward --remove tcp:9222 > /dev/null 2>&1 || true
socket_ready=0
for _ in $(seq 1 90); do
  pid="$(adb shell pidof dev.theninodev.baka | tr -d '\r' || true)"
  if [ -n "$pid" ] \
    && adb shell cat /proc/net/unix 2>/dev/null | grep -q "webview_devtools_remote_$pid"; then
    adb forward tcp:9222 "localabstract:webview_devtools_remote_$pid" > /dev/null 2>&1
    socket_ready=1
    break
  fi
  sleep 2
done
test "$socket_ready" = "1"

# The activity loads the workspace from the loopback server in the same
# process. The title comes from the static index.html, so a BAKA title on a
# http://127.0.0.1 URL proves the server served the bundle and the WebView
# parsed and committed it.
python3 - <<'PY'
import json
import sys
import time
import urllib.request

deadline = time.time() + 120
last = "no DevTools response"
while time.time() < deadline:
    try:
        with urllib.request.urlopen("http://127.0.0.1:9222/json", timeout=5) as handle:
            targets = json.load(handle)
        pages = [target for target in targets if target.get("type") == "page"]
        if pages:
            page = pages[0]
            last = page
            if page.get("url", "").startswith("http://127.0.0.1:") and "BAKA" in page.get("title", ""):
                print(page.get("title"), page.get("url"))
                sys.exit(0)
    except Exception as error:
        last = f"{type(error).__name__}: {error}"
    time.sleep(2)
sys.exit(f"workspace page did not load: {last}")
PY

adb exec-out screencap -p > android-smoke.png
adb logcat -d > android-logcat.txt
adb shell cat /proc/net/unix 2>/dev/null | grep webview_devtools > android-sockets.txt || true
