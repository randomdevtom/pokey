#!/usr/bin/env bash
# selftest.sh POKEY [MODE]: a simulated friend visits a real Pokey on this
# computer (moves the real cursor, clicks, pulls the gun, shoots) and we check
# what happened. MODE is "window" (default) or "headless".
# Fails on a crash, a panic, or a visit where nothing worked.
set -u
BIN="$1"; MODE="${2:-window}"
LOG="$(mktemp -d)/selftest.log"
export RUST_LOG=pokey=debug,info NO_COLOR=1 RUST_BACKTRACE=1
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
  for attempt in 1 2 3 4 5 6 7 8 9 10; do
    "$NUDGE" -40,0,10 40,0,60 || echo "selftest: nudge failed"
    sleep 2
    if grep -aq "crossing to your neighbor" "$LOG"; then crossed=yes; break; fi
    sleep 2 # the fake friend's door may be closed for a while
  done
  if [ "$crossed" = yes ]; then
    sleep 3
    "$NUDGE" keys:29+56+34 wait:500 click wait:1500 keys:29+56+16 || echo "selftest: nudge failed"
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
visit=$(grep -a "fake friend saw your screen in their bubble" "$LOG" | tail -1)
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
check "shots landed" "$([ "${shots:-0}" -gt 0 ] && echo yes || echo no)" "${shots:-0} shots"
check "neighbor's log fetched" "$logs" "pokey logs"
check "clicks and moves applied" "$([ "$inputs" = 0 ] && echo yes || echo no)" "$inputs failures"
if [ "${CROSS:-yes}" = yes ]; then
  check "crossed to the neighbor" "$crossed" "edge crossing"
  check "saw the neighbor's whole screen" "$(has "showed your neighbor's whole screen")" "full view"
  check "pulled the gun" "$(has "gun out")" "Ctrl+Alt+G"
  check "a shot landed over there" "$(has "your shot landed")" "click with the gun"
  check "came home with the eject key" "$(has "eject key: coming home")" "Ctrl+Alt+Q"
fi
[ "$ok" = yes ]
