#!/usr/bin/env bash
#
# stack_probe.sh — drive every SAFE web endpoint of a kiln flashed with
# `scripts/compile.sh --debug` (the `stack-debug` image), then print the Core 0 /
# Core 1 stack high-water lines the firmware logs. This is how the real stack peak
# of the picoserve web poll is measured; the static numbers in PICOSERVE_RAM.md
# are only a lower bound.
#
# Usage:
#   scripts/stack_probe.sh <host>            # host or ip[:port], e.g. 192.168.1.50
#   scripts/stack_probe.sh <host> --no-write # skip the throwaway-profile PUT/DELETE
#   scripts/stack_probe.sh <host> --rounds N # concurrent-burst rounds (default 5)
#
# WHAT IT DOES (and only this):
#   GET  /api/status /api/scheduled /api/config /  /tuning
#   GET  /api/files/{profiles,logs,diag}    every page, following next_offset
#   GET  /api/files/<dir>/<first file>      one download per directory
#   GET  /api/logs and /api/logs?since=<X-Log-Seq>, plus a stale ?since= (reset path)
#   OPTIONS preflights
#   PUT + DELETE of ONE throwaway profile, only while the kiln is IDLE and only if
#        that name does not already exist
#   a few rounds of concurrent GETs (the firmware has one web worker: they queue)
#
# WHAT IT NEVER DOES: start a run, tuning or schedule, POST anything (so no config
# change, stop, shutdown, clear-error or reboot). Every request goes through
# `call`, which refuses any method but GET/OPTIONS/PUT/DELETE and refuses PUT/DELETE
# on anything but the throwaway file. Read it before trusting it with a hot kiln.
#
# The high-water task logs every 30 s (kiln-firmware/src/stack.rs, target `stack`),
# so after the traffic the script waits up to ~45 s for a line that was written
# AFTER it. The high-water is a maximum since boot, so run this against a freshly
# booted image for a clean per-route reading, or compare successive runs.

set -u

HOST=""
WRITE=1
ROUNDS=5
while [ $# -gt 0 ]; do
    case "$1" in
        --no-write) WRITE=0 ;;
        --rounds) shift; ROUNDS="${1:-5}" ;;
        -h|--help) sed -n '2,32p' "$0"; exit 0 ;;
        -*) echo "unknown option: $1" >&2; exit 2 ;;
        *) HOST="$1" ;;
    esac
    shift
done
[ -n "$HOST" ] || { sed -n '2,10p' "$0"; exit 2; }
case "$ROUNDS" in ''|*[!0-9]*) echo "--rounds needs a number" >&2; exit 2 ;; esac
BASE="http://$HOST"

# The one file this script may create/delete. Safe filename, never a real profile.
PROBE_NAME="stackprobe_tmp.json"
PROBE_PATH="/api/files/profiles/$PROBE_NAME"
# Same shape as profiles/test_ramp.json (so it passes profile validation), minified.
PROBE_BODY='{"name":"StackProbe","temp_units":"c","steps":[{"type":"ramp","target_temp":100,"desired_rate":200,"min_rate":150},{"type":"hold","target_temp":100,"duration":300},{"type":"ramp","target_temp":50}]}'

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

FAILS=0
note() { printf '%s\n' "$*"; }
warn() { printf 'WARN: %s\n' "$*" >&2; FAILS=$((FAILS + 1)); }

# call METHOD PATH [extra curl args...]  -> writes the body to $TMP/body and the
# response headers to $TMP/hdr; prints the HTTP status. The only way this script
# talks to the kiln.
call() {
    local method="$1" path="$2"
    shift 2
    case "$method" in
        GET|OPTIONS) ;;
        PUT|DELETE)
            [ "$path" = "$PROBE_PATH" ] || { echo "REFUSED $method $path" >&2; exit 3; } ;;
        *) echo "REFUSED $method $path" >&2; exit 3 ;;
    esac
    # curl still prints 000 via -w when it cannot connect or times out.
    curl -sS --max-time "${CALL_TIMEOUT:-20}" -X "$method" -D "$TMP/hdr" -o "$TMP/body" \
        -w '%{http_code}' "$@" "$BASE$path" 2>"$TMP/err" || true
}

expect_ok() { # label status
    case "$2" in
        2??) note "  ok   $1 ($2)" ;;
        *) warn "$1 -> HTTP $2 $(head -c 120 "$TMP/err" 2>/dev/null)" ;;
    esac
}

header() { # name -> value of a response header from the last call (CR stripped)
    grep -i "^$1:" "$TMP/hdr" 2>/dev/null | head -1 | sed 's/^[^:]*: *//' | tr -d '\r'
}

json_num() { # key  (reads $TMP/body)
    grep -o "\"$1\": *[0-9]*" "$TMP/body" | head -1 | sed 's/.*: *//'
}

note "== stack_probe: $BASE =="

# --- 0. reachability + state ------------------------------------------------
st="$(call GET /api/status)"
expect_ok "GET /api/status" "$st"
[ "$st" = "000" ] && { echo "kiln not reachable at $BASE" >&2; exit 1; }
STATE="$(grep -o '"state": *"[A-Z]*"' "$TMP/body" | head -1 | sed 's/.*"\([A-Z]*\)"$/\1/')"
note "  kiln state: ${STATE:-unknown}"

# Baseline: the log sequence before our traffic, and whether this is a debug image.
st="$(call GET /api/logs)"
expect_ok "GET /api/logs (full)" "$st"
SEQ0="$(header X-Log-Seq)"
if [ -n "$SEQ0" ]; then
    note "  X-Log-Seq: $SEQ0 (incremental logs supported)"
else
    note "  no X-Log-Seq header: older firmware, will use full /api/logs"
fi

# --- 1. plain reads ----------------------------------------------------------
note "== reads =="
for p in /api/status /api/scheduled /api/config / /tuning; do
    expect_ok "GET $p" "$(call GET "$p")"
done
for p in /api/status /api/files/logs /api/files/profiles/x.json /api/logs; do
    expect_ok "OPTIONS $p" "$(call OPTIONS "$p")"
done

# --- 2. file listings, every page --------------------------------------------
note "== file listings (paged) =="
for dir in profiles logs diag; do
    offset=0; page=0; total=0
    while [ "$page" -lt 64 ]; do
        path="/api/files/$dir"
        [ "$offset" -gt 0 ] && path="$path?offset=$offset"
        st="$(call GET "$path")"
        case "$st" in
            403) note "  skip $dir: kiln not IDLE (file ops are idle-only)"; break ;;
            2??) ;;
            *) warn "GET $path -> HTTP $st"; break ;;
        esac
        n="$(grep -o '"name"' "$TMP/body" | wc -l | tr -d ' ')"
        total=$((total + n))
        if [ "$page" -eq 0 ]; then
            first="$(grep -o '"name":"[^"]*"' "$TMP/body" | head -1 | sed 's/"name":"\(.*\)"/\1/')"
            printf '%s' "$first" >"$TMP/first_$dir" # kept in a file: bash 3.2 has no maps
        fi
        page=$((page + 1))
        if grep -q '"complete":false' "$TMP/body"; then
            next="$(json_num next_offset)"
            [ -n "$next" ] && [ "$next" -gt "$offset" ] || { warn "$dir: paging did not advance"; break; }
            offset="$next"
        else
            break # complete, or an older firmware with no paging fields
        fi
    done
    note "  ok   $dir: $total entries in $page page(s)"
done

# --- 3. downloads ------------------------------------------------------------
note "== downloads =="
for dir in profiles logs diag; do
    f="$(cat "$TMP/first_$dir" 2>/dev/null)"
    [ -n "$f" ] || { note "  skip $dir: empty"; continue; }
    # A log can be hundreds of KB over a 1 KiB-per-chunk stream: allow a minute.
    expect_ok "GET /api/files/$dir/$f" "$(CALL_TIMEOUT=60 call GET "/api/files/$dir/$f")"
done

# --- 4. logs: full, incremental, stale since ---------------------------------
note "== /api/logs =="
st="$(call GET /api/logs)"; expect_ok "full" "$st"
seq="$(header X-Log-Seq)"
if [ -n "$seq" ]; then
    expect_ok "since=<current>" "$(call GET "/api/logs?since=$seq")"
    expect_ok "since=<future> (reboot path)" "$(call GET "/api/logs?since=999999999999")"
    if [ "$(header X-Log-Reset)" = "1" ]; then
        note "  ok   future since -> X-Log-Reset: 1"
    else
        warn "future since did not set X-Log-Reset"
    fi
    expect_ok "since=0 (stale path)" "$(call GET "/api/logs?since=0")"
fi

# --- 5. write path: throwaway profile, IDLE only -----------------------------
if [ "$WRITE" -eq 1 ]; then
    note "== throwaway profile PUT/DELETE =="
    if [ "$STATE" != "IDLE" ]; then
        note "  skip: kiln is ${STATE:-unknown}, not IDLE"
    else
        st="$(call GET "$PROBE_PATH")"
        if [ "$st" != "404" ]; then
            note "  skip: $PROBE_NAME already exists or the check failed (HTTP $st); not overwriting"
        else
            printf '%s' "$PROBE_BODY" >"$TMP/probe.json"
            put="$(call PUT "$PROBE_PATH" -H 'Content-Type: text/plain; charset=utf-8' --data-binary "@$TMP/probe.json")"
            expect_ok "PUT $PROBE_NAME" "$put"
            expect_ok "GET $PROBE_NAME (round trip)" "$(call GET "$PROBE_PATH")"
            case "$put" in
                2??)
                    del="$(call DELETE "$PROBE_PATH")"
                    expect_ok "DELETE $PROBE_NAME" "$del"
                    case "$del" in 2??) ;; *)
                        note "  LEFTOVER: remove it by hand: curl -X DELETE $BASE$PROBE_PATH" ;;
                    esac ;;
            esac
        fi
    fi
fi

# --- 6. concurrent requests --------------------------------------------------
note "== concurrent GETs ($ROUNDS rounds x 4) =="
r=0
while [ "$r" -lt "$ROUNDS" ]; do
    for p in /api/status /api/logs /api/files/profiles /api/config; do
        curl -sS --max-time 30 -o /dev/null -w "%{http_code}\n" "$BASE$p" >>"$TMP/conc" 2>>"$TMP/err" &
    done
    wait
    r=$((r + 1))
done
okc="$(grep -c '^2' "$TMP/conc" 2>/dev/null || true)"
note "  $okc/$((ROUNDS * 4)) concurrent requests answered 2xx (non-2xx can be 403 on listings if not IDLE)"

# --- 7. read the high-water --------------------------------------------------
note "== stack high-water =="
if [ -n "$SEQ0" ]; then
    # Wait for a line written after our traffic: poll only what is newer than the
    # sequence taken now.
    call GET /api/logs >/dev/null
    after="$(header X-Log-Seq)"
    waited=0
    : >"$TMP/hw"
    while [ "$waited" -le 45 ]; do
        call GET "/api/logs?since=${after:-0}" >/dev/null
        grep 'highwater' "$TMP/body" >>"$TMP/hw" 2>/dev/null
        [ -s "$TMP/hw" ] && break
        sleep 5; waited=$((waited + 5))
    done
else
    sleep 35
    call GET /api/logs >/dev/null
    grep 'highwater' "$TMP/body" >"$TMP/hw" 2>/dev/null
fi
if [ -s "$TMP/hw" ]; then
    tail -n 3 "$TMP/hw"
else
    echo "no 'highwater' line seen: is this image built with scripts/compile.sh --debug?" >&2
    FAILS=$((FAILS + 1))
fi
note "Compare 'core0 used' with the region size in PICOSERVE_RAM.md and 'core1 used' with 16384."

if [ "$FAILS" -gt 0 ]; then
    note "== done with $FAILS warning(s) =="
    exit 1
fi
note "== done =="
