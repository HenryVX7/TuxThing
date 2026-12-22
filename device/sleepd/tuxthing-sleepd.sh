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
# Clock: the Car Thing has no battery-backed clock (every power-up starts at
# 2015-01-01 UTC). Every CLOCK_SAVE_EVERY s the time goes to CLOCK_FILE on the
# persistent /var; at start, a clock behind the saved value is set to it. The PC
# sets the exact time over adb whenever it connects. A clock step (PC sync,
# restore) shifts the internal timers so it never counts as elapsed time.
#
# Boot result: the bootloader takes one of 7 tries on every boot and switches to
# the other system slot when none are left, unless a boot is marked as good. The
# stock app did that; with it off, this marks each boot once Chromium is up.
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
CLOCK_FILE="${CLOCK_FILE:-/var/lib/tuxthing/clock}"   # persistent (ext4 /var)
BRIGHTNESS_FILE="${BRIGHTNESS_FILE:-/var/lib/tuxthing/brightness}"   # level the user chose
CLOCK_SAVE_EVERY="${CLOCK_SAVE_EVERY:-300}"   # s between clock saves (eMMC: keep it rare)
CLOCK_MIN=1420070400                  # 2015-01-01: what the clock starts at after power-up
CLOCK_MAX=4102444800                  # 2100-01-01: anything later is a corrupt file
CLOCK_JUMP="${CLOCK_JUMP:-120}"       # s: a loop step bigger than this is a clock step

# The panel is driven inverted: a higher level is darker, and 0 cuts its power.
BACKLIGHT_DIM=243
SLEEPD_BUILD=''

BOOT_GOOD_AFTER="${BOOT_GOOD_AFTER:-60}"      # s of uptime before a boot counts as good
MISC_DEVICE="${MISC_DEVICE:-/dev/misc}"       # partition with the A/B slot data
UPTIME_FILE="${UPTIME_FILE:-/proc/uptime}"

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

chosen_level() {
    v=$(head -c 8 "$BRIGHTNESS_FILE" 2>/dev/null | tr -d ' \n\r')
    case "$v" in
        ''|*[!0-9]*) return 1 ;;
    esac
    [ "${#v}" -le 3 ] && [ "$v" -ge 1 ] || return 1
    echo "$v"
}

dimmed() {
    v=$(head -c 8 "$BACKLIGHT_DIR/brightness" 2>/dev/null | tr -d ' \n\r')
    case "$v" in
        ''|*[!0-9]*) return 1 ;;
    esac
    { [ "$v" -ge "$BACKLIGHT_DIM" ] || [ "$v" -eq 0 ]; } && [ "$v" != "$(chosen_level)" ]
}

bl_on() {
    echo 0 > "$BACKLIGHT_DIR/bl_power" 2>/dev/null
    if level=$(chosen_level); then
        supervisorctl stop "$BACKLIGHT_PROGRAM" >/dev/null 2>&1
        echo "$level" > "$BACKLIGHT_DIR/brightness" 2>/dev/null
    else
        supervisorctl start "$BACKLIGHT_PROGRAM" >/dev/null 2>&1
    fi
    rm -f "$DARK_FLAG"
}

bl_off() {
    supervisorctl stop "$BACKLIGHT_PROGRAM" >/dev/null 2>&1
    echo 0 > "$BACKLIGHT_DIR/brightness" 2>/dev/null
    : > "$DARK_FLAG"
}

# Saved clock value, or nothing if the file is missing / corrupt / out of range.
clock_saved() {
    v=$(head -c 32 "$CLOCK_FILE" 2>/dev/null | tr -d ' \n\r')
    case "$v" in
        ''|*[!0-9]*) return 1 ;;
    esac
    [ "${#v}" -le 10 ] || return 1
    [ "$v" -ge "$CLOCK_MIN" ] && [ "$v" -lt "$CLOCK_MAX" ] || return 1
    echo "$v"
}

# Write the current time atomically (temp file + mv). Skips a clock that was
# never set (still near 2015) so it can't overwrite a good saved value.
clock_save() {
    v=$(now)
    case "$v" in ''|*[!0-9]*) return 1 ;; esac
    [ "$v" -ge $((CLOCK_MIN + 31536000)) ] || return 1
    mkdir -p "${CLOCK_FILE%/*}" 2>/dev/null
    echo "$v" > "$CLOCK_FILE.tmp" 2>/dev/null && mv -f "$CLOCK_FILE.tmp" "$CLOCK_FILE" 2>/dev/null
}

# Boot: if the clock is behind the saved value, set it to saved + a few seconds.
clock_restore() {
    saved=$(clock_saved) || { log "no saved clock"; return 0; }
    cur=$(now)
    [ "$cur" -lt "$saved" ] || return 0
    target=$((saved + 5))
    if date -u -s "@$target" >/dev/null 2>&1 || date -u -D %s -s "$target" >/dev/null 2>&1; then
        log "clock was behind the saved time; set to $target"
    else
        log "clock was behind the saved time, but setting it failed"
    fi
}

BOOT_FLAG="$STATE_DIR/tuxthing-sleepd.boot-good"   # /tmp is a tmpfs: gone after a reboot

mark_boot_good() {
    up=$(cut -d. -f1 "$UPTIME_FILE" 2>/dev/null)
    case "$up" in ''|*[!0-9]*) return 0 ;; esac
    [ "$up" -ge "$boot_try_at" ] || return 0
    boot_try_at=$((up + 60))
    supervisorctl status chromium 2>/dev/null | grep -q RUNNING || return 0
    boot_done=1
    if phb -r 1 "$MISC_DEVICE" >/dev/null 2>&1; then
        : > "$BOOT_FLAG"
        log "boot marked as good"
    else
        log "marking the boot as good failed"
    fi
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
    clock_save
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

clock_restore

follow_clock() {
    t=$(now)
    step=$((t - prev_t))
    if [ "$step" -lt 0 ] || [ "$step" -gt "$CLOCK_JUMP" ]; then
        log "clock stepped by ${step}s"
        last_ok=$((last_ok + step))
        [ "$last_check" -gt 0 ] && last_check=$((last_check + step))
        wake_until=$((wake_until + step))
        clock_save
        last_save=$t
    fi
    prev_t=$t
}

state=awake
relit=0
boot_done=0
boot_try_at=$BOOT_GOOD_AFTER
if [ -e "$BOOT_FLAG" ] || ! command -v phb >/dev/null 2>&1; then
    boot_done=1
fi
last_ok=$(now)          # boot counts as "PC seen": sleep only after SLEEP_AFTER
last_check=0
wake_until=0
prev_t=$last_ok
last_save=$last_ok
log "started (url=$HEALTH_URL check=${CHECK_EVERY}s sleep_after=${SLEEP_AFTER}s wake_for=${WAKE_FOR}s)"

while :; do
    follow_clock

    if [ $((t - last_save)) -ge "$CLOCK_SAVE_EVERY" ]; then
        clock_save
        last_save=$t
    fi

    [ "$boot_done" = 1 ] || mark_boot_good

    got_input=0
    if [ -s "$INPUT_FLAG" ]; then
        : > "$INPUT_FLAG"
        got_input=1
    fi

    touched_dim=0
    if [ "$got_input" = 1 ] && [ "$state" = awake ] && [ "$relit" = 0 ] && dimmed; then
        touched_dim=1
    fi

    pc_up=""
    if [ $((t - last_check)) -ge "$CHECK_EVERY" ] || [ "$touched_dim" = 1 ]; then
        last_check=$t
        if pc_reachable; then pc_up=1; else pc_up=0; fi
        follow_clock
    fi

    if [ "$pc_up" = 1 ]; then
        last_ok=$t
        relit=0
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
        elif [ "$touched_dim" = 1 ]; then
            log "input: screen on, PC unreachable"
            bl_on
            relit=1
        fi
    elif [ "$state" = sleep ]; then
        if [ "$got_input" = 1 ]; then
            log "input: temporary wake for ${WAKE_FOR}s"
            bl_on
            state=temp
            wake_until=$((t + WAKE_FOR))
        fi
    else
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
