#!/usr/bin/env bash
# GitHub's hosted runners drop the emulator's adb connection for under a second right after an
# instrumentation ends, while the device and adbd keep running.
set -euo pipefail

# Runs <command>, writing its output to <file>, and runs it once more after adb reaches the device
# again when the first run found the device offline or gone.
reconnecting() {
  local file=$1
  shift
  local status=0
  "$@" >"$file" 2>"$file.err" || status=$?
  if [ "$status" -ne 0 ] && grep -qE "device offline|device '[^']*' not found" "$file.err"; then
    cat "$file.err" >&2
    timeout 60 adb wait-for-device
    status=0
    "$@" >"$file" 2>"$file.err" || status=$?
  fi
  cat "$file.err" >&2
  rm "$file.err"
  return "$status"
}

# The focused window names a dialog waiting on a tap, which a step stuck on the device never reports.
diagnose() {
  adb shell dumpsys window | grep -E 'mCurrentFocus|mFocusedApp' >&2 || true
  adb shell dumpsys cpuinfo | head -15 >&2 || true
  adb shell ps | grep -E 'dex2oat|installd|dexopt| pm$|vending|packageinstaller' >&2 || true
  adb logcat -d -v time | grep -vE ' (V|D)/' | tail -300 >&2 || true
}

# A stuck step fails at once with what the device shows, rather than at the job's limit with nothing.
bounded() {
  local seconds=$1
  shift
  local status=0
  timeout "$seconds" "$@" || status=$?
  if [ "$status" -eq 124 ]; then
    echo "no answer from '$*' within $seconds s" >&2
    diagnose
  fi
  return "$status"
}

# Install checks, the prompt and the shade need the screen on and unlocked.
wake() {
  bounded 60 adb shell input keyevent KEYCODE_WAKEUP
  bounded 60 adb shell wm dismiss-keyguard
}
