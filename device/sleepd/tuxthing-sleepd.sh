#!/bin/sh
# tuxthing-sleepd — turn the Car Thing backlight off when the PC is gone.
#
# Runs on the device under supervisord (/etc/supervisor.d/tuxthing-sleepd.conf).
# POSIX / BusyBox ash only.
#
# States:
#   awake  PC reachable, or unreachable for < SLEEP_AFTER s. When the PC is
#          reachable we never touch the backlight (the PC dims it itself).
#   sleep  PC unreachable for >= SLEEP_AFTER s: auto-brightness stopped,
#          brightness=0 (backlight off).
#   temp   asleep + input: backlight on for WAKE_FOR s (each input extends it),
#          then back to sleep.
#   PC reachable again (from sleep or temp) -> full wake: backlight on, timer reset.
#
# Every setting can be overridden from the environment (used by host tests).

TUXTHING_PORT="${TUXTHING_PORT:-8780}"
HEALTH_URL="${HEALTH_URL:-http://127.0.0.1:$TUXTHING_PORT/health}"
CHECK_EVERY="${CHECK_EVERY:-30}"      # s between PC health checks
SLEEP_AFTER="${SLEEP_AFTER:-1800}"    # s of PC unreachable before sleeping (0 = never)
WAKE_FOR="${WAKE_FOR:-30}"            # s a temporary (input) wake lasts
TICK="${TICK:-1}"                     # main loop period, s
WGET_TIMEOUT="${WGET_TIMEOUT:-3}"
BACKLIGHT_DIR="${BACKLIGHT_DIR:-/sys/class/backlight/aml-bl}"
INPUT_GLOB="${INPUT_GLOB:-/dev/input/event0 /dev/input/event1 /dev/input/event2 /dev/input/event3}"
# Bytes per read. evdev rejects reads smaller than one event (EINVAL) and returns
# as soon as >= 1 event is queued. The Car Thing kernel is aarch64 but userspace is
# 32-bit, so events are 16 bytes (not 24). 48 is a multiple of both.
EVENT_SIZE="${EVENT_SIZE:-48}"
STATE_DIR="${STATE_DIR:-/tmp}"
BACKLIGHT_PROGRAM="${BACKLIGHT_PROGRAM:-backlight}"   # supervisord ALS program

INPUT_FLAG="$STATE_DIR/tuxthing-sleepd.input"
READERS=""

log() {
    echo "tuxthing-sleepd[$(date +%s)]: $*"
}

now() {
    date +%s
}

# NOTE: on this panel bl_power=4 does NOT turn the backlight off (verified on
# hardware); brightness 0 with the ALS daemon stopped does. The ALS daemon picks
# the level again when restarted.
DARK_FLAG="$STATE_DIR/tuxthing-sleepd.dark"

bl_on() {
    echo 0 > "$BACKLIGHT_DIR/bl_power" 2>/dev/null
    supervisorctl start "$BACKLIGHT_PROGRAM" >/dev/null 2>&1
    rm -f "$DARK_FLAG"
}

bl_off() {
    supervisorctl stop "$BACKLIGHT_PROGRAM" >/dev/null 2>&1
    echo 0 > "$BACKLIGHT_DIR/brightness" 2>/dev/null
    : > "$DARK_FLAG"
}

pc_reachable() {
    wget -q -T "$WGET_TIMEOUT" -O /dev/null "$HEALTH_URL" >/dev/null 2>&1
}

cleanup() {
    trap - EXIT INT TERM HUP
    for pid in $READERS; do
        kill "$pid" 2>/dev/null
    done
    bl_on
    rm -f "$INPUT_FLAG"
    log "exit: backlight restored"
}

# One background reader per input device; each event appends to INPUT_FLAG.
start_reader() {
    (
        dpid=""
        trap '[ -n "$dpid" ] && kill "$dpid" 2>/dev/null; exit 0' TERM INT HUP
        while :; do
            dd if="$1" bs="$EVENT_SIZE" count=1 of=/dev/null 2>/dev/null &
            dpid=$!
            if wait "$dpid"; then
                echo x >> "$INPUT_FLAG"
            else
                sleep 5    # device missing / unreadable: don't spin
            fi
            dpid=""
        done
    ) &
    READERS="$READERS $!"
}

trap cleanup EXIT
trap 'exit 143' TERM
trap 'exit 130' INT
trap 'exit 129' HUP

: > "$INPUT_FLAG"
for dev in $INPUT_GLOB; do
    if [ -e "$dev" ]; then
        start_reader "$dev"
    else
        log "input device $dev missing; skipped"
    fi
done

# If a previous instance died while asleep, don't stay dark.
if [ -e "$DARK_FLAG" ] || [ "$(cat "$BACKLIGHT_DIR/brightness" 2>/dev/null)" = "0" ] \
   || [ "$(cat "$BACKLIGHT_DIR/bl_power" 2>/dev/null)" != "0" ]; then
    log "backlight was off at start; turning on"
    bl_on
fi

state=awake
last_ok=$(now)          # boot counts as "PC seen": sleep only after SLEEP_AFTER
last_check=0
wake_until=0
log "started (url=$HEALTH_URL check=${CHECK_EVERY}s sleep_after=${SLEEP_AFTER}s wake_for=${WAKE_FOR}s)"

while :; do
    t=$(now)

    got_input=0
    if [ -s "$INPUT_FLAG" ]; then
        : > "$INPUT_FLAG"
        got_input=1
    fi

    pc_up=""
    if [ $((t - last_check)) -ge "$CHECK_EVERY" ]; then
        last_check=$t
        if pc_reachable; then pc_up=1; else pc_up=0; fi
        t=$(now)
    fi

    if [ "$pc_up" = 1 ]; then
        last_ok=$t
        if [ "$state" != awake ]; then
            log "PC reachable: full wake"
            bl_on
            state=awake
        fi
    elif [ "$state" = awake ]; then
        if [ "$SLEEP_AFTER" -gt 0 ] && [ $((t - last_ok)) -ge "$SLEEP_AFTER" ]; then
            log "PC unreachable for $((t - last_ok))s: sleeping"
            bl_off
            state=sleep
        fi
    elif [ "$state" = sleep ]; then
        if [ "$got_input" = 1 ]; then
            log "input: temporary wake for ${WAKE_FOR}s"
            bl_on
            state=temp
            wake_until=$((t + WAKE_FOR))
        fi
    else  # temp
        if [ "$got_input" = 1 ]; then
            wake_until=$((t + WAKE_FOR))
        elif [ "$t" -ge "$wake_until" ]; then
            log "no input for ${WAKE_FOR}s: back to sleep"
            bl_off
            state=sleep
        fi
    fi

    sleep "$TICK"
done
