#!/usr/bin/env bash
# selftest.sh POKEY [MODE]: a simulated friend visits a real Pokey on this
# computer (moves the real cursor, clicks, pulls the gun, shoots) and we check
# what happened. MODE is "window" (default) or "headless".
# Fails on a crash, a panic, or a visit where nothing worked.
set -u
BIN="$1"; MODE="${2:-window}"
LOG="$(mktemp -d)/selftest.log"
export RUST_LOG=pokey=debug,input_capture=debug,info NO_COLOR=1 RUST_BACKTRACE=1
case "$(uname -s)" in
  MINGW*|MSYS*|CYGWIN*) export POKEY_SOCKET='\\.\pipe\pokey-selftest' ;;
  *) export POKEY_SOCKET="$(mktemp -d)/pokey.sock" ;;
esac
export POKEY_FILES_DIR="$(mktemp -d)"

args=(--fake-friend)
[ "$MODE" = headless ] && args+=(--headless)
"$BIN" "${args[@]}" >"$LOG" 2>&1 </dev/null &
P=$!
sleep 12
"$BIN" door open || echo "selftest: could not open the door"
# The fake friend visits every 15 s; give it two visits.
sleep 40
logs=no
"$BIN" logs && logs=yes

# Now this side visits: walk the real pointer off the right edge (the fake
# friend sits there), pull the gun, shoot, and come home with the eject key.
NUDGE="$(dirname "$BIN")/examples/nudge"
crossed=no
if [ "${CROSS:-yes}" = yes ]; then
  # Start right after the fake friend opens their door (it closes it again
  # 20 seconds later), so the visit isn't cut short.
  opened="$(grep -ac "fake friend opens their door" "$LOG")"
  for _ in $(seq 1 45); do
    [ "$(grep -ac "fake friend opens their door" "$LOG")" -gt "$opened" ] && break
    sleep 1
  done
  # Walk right in small steps and stop as soon as the pointer crosses, so it
  # doesn't carry on across the friend's screen to the next neighbor.
  "$NUDGE" -40,0,5 || echo "selftest: nudge failed"
  for _ in $(seq 1 80); do
    "$NUDGE" 40,0,3 || echo "selftest: nudge failed"
    if grep -aq "crossing to your neighbor" "$LOG"; then crossed=yes; break; fi
  done
  if [ "$crossed" = yes ]; then
    # Into the friend's screen a little, then gun, shot, and home.
    # Pistol: one click. AK (the gun key again): hold the button.
    "$NUDGE" 30,10,4 wait:300 keys:29+56+34 wait:500 click wait:1200 \
      keys:29+56+34 wait:500 press wait:700 release wait:1200 keys:29+56+16 \
      || echo "selftest: nudge failed"
    sleep 2
  fi
fi
alive=yes
kill -0 "$P" 2>/dev/null || alive=no
kill "$P" 2>/dev/null; wait "$P" 2>/dev/null

# Plain text: no color codes in the way of the checks.
perl -pi -e 's/\e\[[0-9;]*m//g' "$LOG"
echo "----- log -----"; cat "$LOG"; echo "---------------"
has() { grep -aq "$1" "$LOG" && echo yes || echo no; }
# The fullest visit: one cut short (the friend went home as I crossed)
# says nothing.
visit=$(grep -a "fake friend saw your screen in their bubble" "$LOG" \
  | awk '{ s = 0; f = 0; if (match($0, /shots=[0-9]+/)) s = substr($0, RSTART + 6, RLENGTH - 6); if (match($0, /frames=[0-9]+/)) f = substr($0, RSTART + 7, RLENGTH - 7); print s * 100000 + f "\t" $0 }' \
  | sort -n | tail -1 | cut -f2-)
frames=$(echo "$visit" | sed -n 's/.*frames=\([0-9]*\).*/\1/p')
shots=$(echo "$visit" | sed -n 's/.*shots=\([0-9]*\).*/\1/p')
panics=$(grep -ac "panicked" "$LOG")
inputs=$(grep -ac "could not apply the visitor's input" "$LOG")

ok=yes
check() { # name, pass?, detail
  printf '| %s | %s | %s |\n' "$1" "$([ "$2" = yes ] && echo pass || echo FAIL)" "$3" | tee -a "${GITHUB_STEP_SUMMARY:-/dev/null}"
  [ "$2" = yes ] || ok=no
}
printf '| check | result | detail |\n|---|---|---|\n' | tee -a "${GITHUB_STEP_SUMMARY:-/dev/null}"
check "still running after the visits" "$alive" "pid $P"
check "no panics" "$([ "$panics" = 0 ] && echo yes || echo no)" "$panics panics"
check "a visit happened" "$([ -n "$visit" ] && echo yes || echo no)" "${visit:-no visit logged}"
check "the visitor saw this screen" "$([ "${frames:-0}" -gt 0 ] && echo yes || echo no)" "${frames:-0} frames"
check "shots landed (pistol, then an AK spray)" "$([ "${shots:-0}" -ge 4 ] && echo yes || echo no)" "${shots:-0} shots"
check "neighbor's log fetched" "$logs" "pokey logs"
check "clicks and moves applied" "$([ "$inputs" = 0 ] && echo yes || echo no)" "$inputs failures"
if [ "${CROSS:-yes}" = yes ]; then
  check "crossed to the neighbor" "$crossed" "edge crossing"
  check "saw the neighbor's whole screen" "$(has "showed your neighbor's whole screen")" "full view"
  check "pulled the gun" "$(has "gun out")" "Ctrl+Alt+G"
  landed=$(grep -ac "your shot landed" "$LOG")
  check "a shot landed over there" "$([ "$landed" -ge 1 ] && echo yes || echo no)" "click with the gun"
  check "switched to the AK" "$(has "gun out: AK-47")" "Ctrl+Alt+G twice"
  check "the AK kept firing" "$([ "$landed" -ge 4 ] && echo yes || echo no)" "$landed shots landed"
  check "came home with the eject key" "$(has "eject key: coming home")" "Ctrl+Alt+Q"
fi
[ "$ok" = yes ]
