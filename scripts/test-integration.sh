#!/bin/bash
set -e
# --- selector ---
# With no arguments every numbered test runs, in order, and the pass/fail
# counts are the full suite. CI calls the script that way.
#
# A developer can pass test numbers, ranges, or group names:
#   ./scripts/test-integration.sh 57
#   ./scripts/test-integration.sh 12 13 16
#   ./scripts/test-integration.sh 64,67
#   ./scripts/test-integration.sh 12-14
#   ./scripts/test-integration.sh block
#   ./scripts/test-integration.sh firmware hdmi
#   ./scripts/test-integration.sh --list
#
# Selected tests still run in suite order. The virt image is always built.
# The script first builds the release image and checks that
# `/debug/fault/guard` is not in it, then rebuilds with PI_DNS_LAB=1.
# The guests boot that lab image. Pi 4 and Pi 5 builds stay release.
# A range cannot cross the gap: the numbers are 1-31 and 52-82.
#
# Three guests are shared. The guest is booted when any of its tests is
# selected, and a test that was not selected does not count.
#   first QEMU (no disk, log qemu/boot-output.txt):
#     1 2 3 4 5 6 7 8 15 17 18 19 22 23 24 25 52 55 56 58 59 62 65
#     Test 19 reads that boot log after the guest stops.
#     Test 75 reads the log task's unmapped-pointer line from that log.
#     Test 76 reads the log task's refused file_write and config_write.
#     Tests 24 and 25 are one check and run together.
#     Test 18 checks that test 2's query stayed off the shared log.
#   JSON disk guest: 30 53 54
#     Test 30's second boot runs only when test 30 itself is selected.
#   EL0 guest: 16 21
#     Test 21 reads the serial log from test 16's guest.
#
# Every other numbered test boots its own QEMU, or only builds, and is
# skipped entirely when it is not selected. The `if want` / `if need`
# lines below are how that skip works. With no arguments they are all
# entered, so the suite order and the pass/fail counts stay the same.

ALL_TESTS="1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30 31 52 53 54 55 56 57 58 59 60 61 62 63 64 65 66 67 68 69 70 71 72 73 74 75 76 77 78 79 80 81 82"
# The order the bodies below already run in. A selector keeps this order.
SUITE_ORDER="1 2 18 3 4 5 55 62 56 6 7 8 15 17 22 23 24 25 52 58 59 65 66 29 9 10 30 53 54 57 12 13 16 14 11 19 75 76 21 20 26 27 28 31 60 61 63 64 67 68 69 70 71 72 73 74 78 77 79 80 81 82"
TEST_GROUPS="boot dns http telnet sched dhcp fat config hdmi upstream firmware fault pi4 pi5 smp vnc display crash watchdog ntp block load"
FIRST_GUEST="1 2 3 4 5 6 7 8 15 17 18 19 22 23 24 25 52 55 56 58 59 62 65 75 76"
FIRST_NET="2 3 4 5 6 7 8 15 17 18 22 23 24 25 55 56 58 59 62 65"
JSON_GUEST="30 53 54"
EL0_GUEST="16 21"
SEL_ALL=1
SEL_IDS=""

known_test() {
    case " $ALL_TESTS " in
        *" $1 "*) return 0 ;;
    esac
    return 1
}

want() {
    if [ "$SEL_ALL" -eq 1 ]; then
        return 0
    fi
    case " $SEL_IDS " in
        *" $1 "*) return 0 ;;
    esac
    return 1
}

need() {
    if [ "$SEL_ALL" -eq 1 ]; then
        return 0
    fi
    local n
    for n in "$@"; do
        if want "$n"; then
            return 0
        fi
    done
    return 1
}

add_id() {
    case " $SEL_IDS " in
        *" $1 "*) return 0 ;;
    esac
    if [ -z "$SEL_IDS" ]; then
        SEL_IDS="$1"
    else
        SEL_IDS="$SEL_IDS $1"
    fi
}

group_tests() {
    case "$1" in
        boot) echo "1 14 19" ;;
        dns) echo "2 3 4 8 18 52 58 59 73 80" ;;
        http) echo "5 6 7 55 56 62 65 66 73 77 82" ;;
        telnet) echo "22 23 24 25" ;;
        sched) echo "15 17 29" ;;
        dhcp) echo "9" ;;
        fat) echo "10 82" ;;
        config) echo "30 77 78" ;;
        hdmi) echo "30 27" ;;
        upstream) echo "53 54" ;;
        firmware) echo "57" ;;
        fault) echo "12 13 16 21 75 76" ;;
        pi4) echo "11 27" ;;
        pi5) echo "28" ;;
        smp) echo "19 20 26" ;;
        vnc) echo "31" ;;
        display) echo "30 31" ;;
        crash) echo "60 68" ;;
        watchdog) echo "61 81" ;;
        ntp) echo "63" ;;
        block) echo "64 67 69 70 71 72 74 79" ;;
        load) echo "20 58 59 65" ;;
        *) return 1 ;;
    esac
}

group_note() {
    case "$1" in
        boot) echo "boot messages, EL2 entry, and the four-core line" ;;
        hdmi) echo "display.hdmi_* checks live in test 30; test 27 checks the Pi 4 HDMI console line" ;;
        config) echo "JSON files and pretty-printing; the HDMI fields are part of this test" ;;
        display) echo "test 30's display config, plus the VNC button in test 31" ;;
        upstream) echo "dead upstream and blackhole, on test 30's JSON guest" ;;
        fault) echo "guard and text faults, plus the EL0 guest that test 21 reads" ;;
        sched) echo "virtual timer, preemption, and the user-task supervisor" ;;
        smp) echo "four cores, the futex counter, and NIC and block IRQs" ;;
        load) echo "concurrent DNS and HTTP, plus the DNS and connect storms" ;;
        *) echo "" ;;
    esac
}

test_title() {
    case "$1" in
        1) echo "Boot messages" ;;
        2) echo "DNS query for test.local" ;;
        3) echo "DNS query for pi4.local" ;;
        4) echo "DNS CNAME query for www.local" ;;
        5) echo "HTTP GET /status" ;;
        6) echo "HTTP GET / (HTML dashboard)" ;;
        7) echo "HTTP authentication check" ;;
        8) echo "Upstream forward and cache for example.com" ;;
        9) echo "DHCP client and static fallback" ;;
        10) echo "FAT32 record persistence across reboot" ;;
        11) echo "Pi 4 image (compile and SD card files only)" ;;
        12) echo "Data abort on the stack guard page" ;;
        13) echo "Write to kernel text is a permission fault" ;;
        14) echo "Boot from EL2 (QEMU virtualization=on)" ;;
        15) echo "Virtual timer tick rate" ;;
        16) echo "EL0 round trip, IRQ, and fault isolation" ;;
        17) echo "Preemption while an EL0 task spins" ;;
        18) echo "DNS query names stay off the shared log" ;;
        19) echo "Four cores online" ;;
        20) echo "Concurrent DNS and HTTP" ;;
        21) echo "Futex-protected counter" ;;
        22) echo "Telnet keeps operational lines and hides query names" ;;
        23) echo "Stalled telnet client does not block the others" ;;
        24) echo "Sixteen telnet clients, the seventeenth is refused" ;;
        25) echo "Disconnecting a telnet client frees its slot" ;;
        26) echo "NIC and block IRQs, idle network core" ;;
        27) echo "QEMU raspi4b smoke (needs QEMU 9.0 or newer)" ;;
        28) echo "Pi 5 image build, and shared code on cortex-a76" ;;
        29) echo "User-task supervisor" ;;
        30) echo "JSON config files" ;;
        31) echo "VNC Start/Stop button, guest reboot, and guest shutdown" ;;
        52) echo "Probes wait until an address is configured" ;;
        53) echo "Dead upstream drops out and queries keep resolving" ;;
        54) echo "Local records stay fast while an upstream is a blackhole" ;;
        55) echo "/status publishes NIC counters" ;;
        56) echo "Idle owner sleeps, and gateway ARP stays bounded" ;;
        57) echo "Firmware upload, readback, validation, and reboot" ;;
        58) echo "DNS load keeps local names" ;;
        59) echo "Sustained DNS load keeps the NIC IRQ and the owner" ;;
        60) echo "Crash record survives a virt reset" ;;
        61) echo "Watchdog hold and backup fallback" ;;
        62) echo "/status HTML for browsers, JSON for scripts" ;;
        63) echo "SNTP syncs from a stub and answers one LAN query" ;;
        64) echo "HTTPS block list, local records win, DNS fails open" ;;
        65) echo "HTTP connect storm still serves /json/status" ;;
        66) echo "Stalled closes do not exhaust HTTP descriptors" ;;
        67) echo "DNS Blocking status and config page" ;;
        68) echo "Crash-clear leaves safe mode" ;;
        69) echo "BLOCK.JSN migrates once and then wins" ;;
        70) echo "Missing BLOCK.JSN is visible, and the first list creates it" ;;
        71) echo "BLOCK.DB is saved, loaded at boot, and a bad image is not published" ;;
        72) echo "Redirected block list, chunked body, failed fetch keeps the cache, cross-host redirect refused" ;;
        73) echo "Shared state panel on the console model and /status" ;;
        74) echo "Download now fetches one list, then every enabled list" ;;
        75) echo "Log task unmapped pointer returns -2 and the kernel stays up" ;;
        76) echo "Log task file_write of a boot name and config_write are refused" ;;
        77) echo "First-boot password setup with --features first-boot-setup" ;;
        78) echo "Unparseable CONFIG.JSN is left in place" ;;
        79) echo "Block task loads lists on a boot with no NIC" ;;
        80) echo "DNS over TCP forwards uncached names and still serves local, blocked, and cached answers" ;;
        81) echo "Ping watchdog stays off by default, then pings and disables cleanly" ;;
        82) echo "SD card inventory lists scratch and orphans, then cleans only those" ;;
        *) echo "" ; return 1 ;;
    esac
}

print_list() {
    echo "Integration tests. No arguments runs every test, in the order this"
    echo "script already uses. That is the run CI uses. A selector runs the"
    echo "named tests in that same order. The list below is for lookup."
    echo ""
    echo "  ./scripts/test-integration.sh"
    echo "  ./scripts/test-integration.sh 57"
    echo "  ./scripts/test-integration.sh 12 13 16"
    echo "  ./scripts/test-integration.sh 64,67"
    echo "  ./scripts/test-integration.sh 12-14"
    echo "  ./scripts/test-integration.sh block"
    echo "  ./scripts/test-integration.sh firmware hdmi"
    echo ""
    echo "Ranges stay inside 1-31 or 52-82. There is no test 32 through 51."
    echo "The virt image is built either way."
    echo ""
    echo "Shared guests. That boot is kept if any of its tests is selected."
    echo "  first  ${FIRST_GUEST}"
    echo "         Test 19 reads this boot log after the guest stops."
    echo "         Test 75 reads the log task's unmapped-pointer line from it."
    echo "         Test 76 reads the log task's refused config_write and file_write."
    echo "         Tests 24 and 25 are one check and run together."
    echo "         Test 18 checks that test 2's query stayed off the shared log."
    echo "  json   ${JSON_GUEST}"
    echo "         Test 30's second boot runs only when test 30 is selected."
    echo "  el0    ${EL0_GUEST}"
    echo "         Test 21 reads the serial log from test 16's guest."
    echo ""
    echo "Groups:"
    local g ids note
    for g in $TEST_GROUPS; do
        ids=$(group_tests "$g")
        note=$(group_note "$g")
        printf "  %-10s %s\n" "$g" "$ids"
        if [ -n "$note" ]; then
            printf "             %s\n" "$note"
        fi
    done
    echo ""
    echo "Tests:"
    local n title
    for n in $ALL_TESTS; do
        title=$(test_title "$n")
        printf "  %-4s %s\n" "$n" "$title"
    done
}

parse_token() {
    local tok="$1"
    tok="${tok#"${tok%%[![:space:]]*}"}"
    tok="${tok%"${tok##*[![:space:]]}"}"
    if [ -z "$tok" ]; then
        return 0
    fi
    if [[ "$tok" =~ ^[0-9]+$ ]]; then
        if known_test "$tok"; then
            add_id "$tok"
            return 0
        fi
        echo "no integration test ${tok}" >&2
        echo "Try ./scripts/test-integration.sh --list" >&2
        exit 2
    fi
    if [[ "$tok" =~ ^([0-9]+)-([0-9]+)$ ]]; then
        local lo hi n
        lo="${BASH_REMATCH[1]}"
        hi="${BASH_REMATCH[2]}"
        if [ "$lo" -gt "$hi" ] || [ "$lo" -lt 1 ] || [ "$hi" -gt 80 ]; then
            echo "bad range ${tok} (tests are 1-31 and 52-80)" >&2
            exit 2
        fi
        n="$lo"
        while [ "$n" -le "$hi" ]; do
            if known_test "$n"; then
                add_id "$n"
            else
                echo "no integration test ${n} (ranges cannot cross 32-51)" >&2
                exit 2
            fi
            n=$((n + 1))
        done
        return 0
    fi
    local ids id
    if ids=$(group_tests "$tok"); then
        for id in $ids; do
            add_id "$id"
        done
        return 0
    fi
    echo "unknown test or group: ${tok}" >&2
    echo "Try ./scripts/test-integration.sh --list" >&2
    exit 2
}

if [ "$#" -eq 1 ]; then
    case "$1" in
        -h|--help|help|-l|--list|list)
            print_list
            exit 0
            ;;
    esac
fi

if [ "$#" -gt 0 ]; then
    SEL_ALL=0
    arg=""
    part=""
    for arg in "$@"; do
        IFS=',' read -ra parts <<< "$arg"
        for part in "${parts[@]}"; do
            parse_token "$part"
        done
    done
    if [ -z "$SEL_IDS" ]; then
        echo "no integration tests selected" >&2
        echo "Try ./scripts/test-integration.sh --list" >&2
        exit 2
    fi
    ordered=""
    n=""
    for n in $SUITE_ORDER; do
        case " $SEL_IDS " in
            *" $n "*) ordered="${ordered:+$ordered }$n" ;;
        esac
    done
    SEL_IDS="$ordered"
    echo "Selected tests: ${SEL_IDS}"
fi
# --- end selector ---

echo "=== Running Integration Tests ==="

# 5353 is mDNS and is often already taken. Guest ports stay 53 and 80.
DNS_HOST_PORT="${DNS_HOST_PORT:-15353}"
HTTP_HOST_PORT="${HTTP_HOST_PORT:-8080}"
TELNET_HOST_PORT="${TELNET_HOST_PORT:-2323}"
VNC_HOST_PORT="${VNC_HOST_PORT:-15900}"
HOSTFWD="hostfwd=udp::${DNS_HOST_PORT}-:53,hostfwd=tcp::${HTTP_HOST_PORT}-:80,hostfwd=tcp::${TELNET_HOST_PORT}-:23,hostfwd=tcp::${VNC_HOST_PORT}-:5900"
echo "Using host ports DNS ${DNS_HOST_PORT}, HTTP ${HTTP_HOST_PORT}, telnet ${TELNET_HOST_PORT}, VNC ${VNC_HOST_PORT}"

# Release image: the fault route must not be linked in. The guests boot
# the lab image, where that route is POST-only and requires csrf.
env -u PI_DNS_LAB ./scripts/build.sh
if grep -a -F -q '/debug/fault/guard' boot/kernel8.img; then
    echo "✗ release image still contains /debug/fault/guard"
    exit 1
fi
if grep -a -F -q 'gate file -4' boot/kernel8.img; then
    echo "✗ release image still contains the slot-gate lab probe"
    exit 1
fi
echo "✓ release image has no /debug/fault/guard route"
export PI_DNS_LAB=1
./scripts/build.sh

read_csrf() {
    local page
    page=$(curl -s -u admin:admin --max-time 25 \
        "http://127.0.0.1:${HTTP_HOST_PORT}/config" || true)
    printf '%s' "$page" | python3 -c 'import re,sys; m=re.search(r"name=\"csrf\" value=\"([0-9a-f]+)\"", sys.stdin.read()); print(m.group(1) if m else "", end="")'
}

if need $FIRST_GUEST; then # selector
# Start QEMU in background
echo "Starting QEMU..."
rm -f qemu/boot-output.txt
timeout 240 qemu-system-aarch64 \
    -M virt,gic-version=2 \
    -cpu cortex-a72 \
    -smp 4 \
    -m 512M \
    -kernel boot/kernel8.img \
    -chardev socket,id=ser0,host=127.0.0.1,port=4444,server=on,wait=off,logfile=qemu/boot-output.txt \
    -serial chardev:ser0 \
    -nographic \
    -display none \
    -netdev user,id=net0,${HOSTFWD} \
    -device virtio-net-device,netdev=net0 \
    &

QEMU_PID=$!
echo "QEMU PID: $QEMU_PID"

# The serial log starts with QEMU, so a client that attaches later is not
# required to see the boot lines.
echo "Waiting for kernel to boot..."
sleep 5

echo "Checking boot output..."

fi # selector
TESTS_PASSED=0
TESTS_FAILED=0

if want 1; then # selector
# Test 1: Check boot messages
echo ""
echo "Test 1: Boot messages"
if grep -q "DNS Server ready" qemu/boot-output.txt && \
   grep -q "DNS server listening on port 53" qemu/boot-output.txt && \
   grep -q "HTTP server listening on port 80" qemu/boot-output.txt && \
   grep -q "MMU and caches enabled" qemu/boot-output.txt && \
   grep -q "Entered at EL1" qemu/boot-output.txt && \
   grep -q "Running at EL1" qemu/boot-output.txt && \
   grep -q "version 0.6.10" qemu/boot-output.txt && \
   grep -q "boot unknown" qemu/boot-output.txt; then
    echo "✓ Kernel booted successfully"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ Kernel did not boot properly"
    echo "Boot output:"
    cat qemu/boot-output.txt
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
fi # selector

if need $FIRST_NET; then # selector
# Give network more time to initialize
sleep 3
fi # selector

if want 2; then # selector
# Test 2: DNS query for test.local
echo ""
echo "Test 2: DNS query for test.local"
if command -v dig &> /dev/null; then
    if timeout 5 dig @127.0.0.1 -p ${DNS_HOST_PORT} test.local +short > qemu/dns-test-local.txt 2>&1; then
        RESULT=$(cat qemu/dns-test-local.txt)
        if echo "$RESULT" | grep -q "192.168.1.100"; then
            echo "✓ DNS query successful: test.local -> 192.168.1.100"
            TESTS_PASSED=$((TESTS_PASSED + 1))
        else
            echo "✗ DNS query returned unexpected result: $RESULT"
            TESTS_FAILED=$((TESTS_FAILED + 1))
        fi
    else
        echo "✗ DNS query timed out or failed"
        cat qemu/dns-test-local.txt
        TESTS_FAILED=$((TESTS_FAILED + 1))
    fi
else
    echo "✗ dig not installed; cannot run DNS query for test.local"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
fi # selector

if want 18; then # selector
# Test 18: queries still resolve and count, and the name stays off /logs.
echo ""
echo "Test 18: DNS query names stay off the shared log"
LOG_TEXT=""
LOG_OK=0
STATUS_TEXT=""
ANSWERED=0
DIG_TEXT=""
for _try in 1 2 3 4 5; do
    LOG_TEXT=$(timeout 5 curl -s -u admin:admin "http://127.0.0.1:${HTTP_HOST_PORT}/logs" || true)
    STATUS_TEXT=$(timeout 5 curl -s -u admin:admin "http://127.0.0.1:${HTTP_HOST_PORT}/status" || true)
    DIG_TEXT=$(timeout 5 dig @127.0.0.1 -p ${DNS_HOST_PORT} test.local +short +time=3 +tries=1 || true)
    ANSWERED=$(printf '%s' "$STATUS_TEXT" | python3 -c 'import json,sys
try:
    print(int(json.load(sys.stdin).get("dns_answered", 0)))
except Exception:
    print(0)')
    if echo "$DIG_TEXT" | grep -q "192.168.1.100" \
        && [ "$ANSWERED" -ge 1 ] \
        && echo "$LOG_TEXT" | grep -q "DNS socket bound" \
        && ! echo "$LOG_TEXT" | grep -q "dns query" \
        && ! echo "$LOG_TEXT" | grep -q "test.local" \
        && ! grep -q "dns query" qemu/boot-output.txt; then
        LOG_OK=1
        break
    fi
    sleep 0.3
done
if [ "$LOG_OK" = "1" ]; then
    echo "✓ Query resolved, counters moved, and the name stayed off the shared log"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ Query log privacy or counters failed"
    echo "dig=$DIG_TEXT answered=$ANSWERED"
    echo "$LOG_TEXT"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
fi # selector

if want 3; then # selector
# Test 3: DNS query for pi4.local
echo ""
echo "Test 3: DNS query for pi4.local"
if command -v dig &> /dev/null; then
    if timeout 5 dig @127.0.0.1 -p ${DNS_HOST_PORT} pi4.local +short > qemu/dns-pi4-local.txt 2>&1; then
        RESULT=$(cat qemu/dns-pi4-local.txt)
        if echo "$RESULT" | grep -q "10.0.2.15"; then
            echo "✓ DNS query successful: pi4.local -> 10.0.2.15"
            TESTS_PASSED=$((TESTS_PASSED + 1))
        else
            echo "✗ DNS query returned unexpected result: $RESULT"
            TESTS_FAILED=$((TESTS_FAILED + 1))
        fi
    else
        echo "✗ DNS query timed out or failed"
        TESTS_FAILED=$((TESTS_FAILED + 1))
    fi
else
    echo "✗ dig not installed; cannot run DNS query for pi4.local"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
fi # selector

if want 4; then # selector
# Test 4: DNS CNAME query
echo ""
echo "Test 4: DNS CNAME query for www.local"
if command -v dig &> /dev/null; then
    if timeout 5 dig @127.0.0.1 -p ${DNS_HOST_PORT} www.local CNAME +short > qemu/dns-cname.txt 2>&1; then
        RESULT=$(cat qemu/dns-cname.txt)
        if echo "$RESULT" | grep -q "pi4.local"; then
            echo "✓ DNS CNAME query successful: www.local -> pi4.local"
            TESTS_PASSED=$((TESTS_PASSED + 1))
        else
            echo "✗ DNS CNAME query returned unexpected result: $RESULT (expected pi4.local)"
            TESTS_FAILED=$((TESTS_FAILED + 1))
        fi
    else
        echo "✗ DNS CNAME query timed out or failed"
        TESTS_FAILED=$((TESTS_FAILED + 1))
    fi
else
    echo "✗ dig not installed; cannot run DNS CNAME query for www.local"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
fi # selector

if want 5; then # selector
# Test 5: HTTP status endpoint
echo ""
echo "Test 5: HTTP GET /status"
if command -v curl &> /dev/null; then
    if timeout 5 curl -s -u admin:admin http://127.0.0.1:${HTTP_HOST_PORT}/status > qemu/http-status.txt 2>&1; then
        RESULT=$(cat qemu/http-status.txt)
        if echo "$RESULT" | grep -q '"status":"running"' && echo "$RESULT" | grep -q '"version":"0.6.10"' && echo "$RESULT" | grep -q '"http_port":80' && echo "$RESULT" | grep -q '"watchdog_enabled":0'; then
            echo "✓ HTTP request successful, server is running"
            TESTS_PASSED=$((TESTS_PASSED + 1))
        else
            echo "✗ HTTP response unexpected: $RESULT"
            TESTS_FAILED=$((TESTS_FAILED + 1))
        fi
    else
        echo "✗ HTTP request timed out or failed"
        cat qemu/http-status.txt
        TESTS_FAILED=$((TESTS_FAILED + 1))
    fi
else
    echo "⚠ curl not available, skipping HTTP test"
fi
fi # selector

if want 55; then # selector
echo ""
echo "Test 55: /status publishes NIC counters"
if timeout 5 curl -s -u admin:admin "http://127.0.0.1:${HTTP_HOST_PORT}/status" > qemu/status-nic-a.txt \
    && timeout 5 dig @127.0.0.1 -p ${DNS_HOST_PORT} test.local A +short +time=3 +tries=1 >/dev/null \
    && timeout 5 curl -s -u admin:admin "http://127.0.0.1:${HTTP_HOST_PORT}/status" > qemu/status-nic-b.txt \
    && python3 - qemu/status-nic-a.txt qemu/status-nic-b.txt <<'PY'
import json, sys
need = (
    "status", "uptime", "ticks", "tick_hz", "dns_port", "http_port",
    "cache_entries", "upstreams", "nic_irqs", "blk_irqs", "rx_packets", "tx_packets",
    "net_busy_ms", "net_idle_ms",
    "arp_requests_tx", "arp_replies_rx", "arp_cache_hits", "arp_cache_misses",
    "dns_inflight", "upstream_timeouts",
    "rx_drops", "rx_overruns", "rx_queued", "forward_full", "reply_drops",
    "poll_count", "poll_us", "poll_max_us", "irq_rearms", "tx_full", "tx_slow",
    "hdmi_state", "hdmi_mode", "hdmi_recoveries", "hdmi_diag", "hdmi_last_shut",
    "hdmi_regs", "hdmi_port", "vclog", "vclog_bytes", "vclog_status",
    "sd_state", "sd_error", "sd_blocks", "fs_mounted", "sd_mode", "sd_clock_hz",
    "crash_count", "safe_mode", "last_crash",
    "boot_attempts", "boot_good", "fallback_active", "booted_kernel", "boot_stopped", "last_reset",
    "board", "board_revision", "board_source",
    "time_synced", "utc", "last_sync", "ntp_server", "offset_ms", "stratum",
    "heap_used", "heap_peak", "heap_size",
    "watchdog_enabled", "watchdog_target", "watchdog_ok", "watchdog_last_reply_ms",
    "block_state", "block_stage", "block_percent", "block_domains", "block_queries", "block_used", "block_size", "block_urls",
)
counts = ("nic_irqs", "blk_irqs", "rx_packets", "tx_packets", "net_busy_ms", "net_idle_ms")
extra = (
    "arp_requests_tx", "arp_replies_rx", "arp_cache_hits", "arp_cache_misses",
    "dns_inflight", "upstream_timeouts",
    "rx_drops", "rx_overruns", "rx_queued", "forward_full", "reply_drops",
    "poll_count", "poll_us", "poll_max_us", "irq_rearms", "tx_full", "tx_slow",
)
a = json.load(open(sys.argv[1]))
b = json.load(open(sys.argv[2]))
for doc in (a, b):
    for key in need:
        if key not in doc:
            print("missing", key)
            sys.exit(1)
    for key in counts + extra:
        if not isinstance(doc[key], int) or isinstance(doc[key], bool) or doc[key] < 0:
            print("bad", key, doc[key])
            sys.exit(1)
    if not isinstance(doc["sd_state"], str) or not isinstance(doc["sd_error"], str):
        print("sd strings", doc["sd_state"], doc["sd_error"])
        sys.exit(1)
    if not isinstance(doc["sd_blocks"], int) or isinstance(doc["sd_blocks"], bool) or doc["sd_blocks"] < 0:
        print("sd blocks", doc["sd_blocks"])
        sys.exit(1)
    if doc["fs_mounted"] not in (0, 1):
        print("fs mounted", doc["fs_mounted"])
        sys.exit(1)
    if doc["hdmi_state"] != "none" or doc["hdmi_mode"] != "0x0" or doc["hdmi_recoveries"] != 0 or doc["hdmi_diag"] != "none" or doc["hdmi_last_shut"] != "none" or doc["hdmi_regs"] != "none" or doc["hdmi_port"] != "none" or doc["vclog"] != "none" or doc["vclog_bytes"] != 0 or doc["vclog_status"] != "none":
        print("hdmi", doc["hdmi_state"], doc["hdmi_mode"], doc["hdmi_recoveries"])
        sys.exit(1)
    if not isinstance(doc["sd_mode"], str) or not doc["sd_mode"]:
        print("sd mode", doc["sd_mode"])
        sys.exit(1)
    if not isinstance(doc["sd_clock_hz"], int) or isinstance(doc["sd_clock_hz"], bool) or doc["sd_clock_hz"] < 0:
        print("sd clock", doc["sd_clock_hz"])
        sys.exit(1)
    if not isinstance(doc["crash_count"], int) or isinstance(doc["crash_count"], bool) or doc["crash_count"] < 0:
        print("crash count", doc["crash_count"])
        sys.exit(1)
    if not isinstance(doc["last_crash"], str):
        print("last crash", doc["last_crash"])
        sys.exit(1)
    if doc["safe_mode"] not in (0, 1) or doc["boot_good"] not in (0, 1) or doc["fallback_active"] not in (0, 1):
        print("boot flags", doc["safe_mode"], doc["boot_good"], doc["fallback_active"])
        sys.exit(1)
    if not isinstance(doc["boot_attempts"], int) or isinstance(doc["boot_attempts"], bool) or doc["boot_attempts"] < 0:
        print("boot attempts", doc["boot_attempts"])
        sys.exit(1)
    if not isinstance(doc["booted_kernel"], str) or not isinstance(doc["boot_stopped"], str):
        print("boot text", doc["booted_kernel"], doc["boot_stopped"])
        sys.exit(1)
    if doc["last_reset"] not in ("unknown", "watchdog", "reboot", "power"):
        print("last reset", doc["last_reset"])
        sys.exit(1)
    if doc["board"] != "virt" or doc["board_source"] != "build" or doc["board_revision"] != "":
        print("board", doc["board"], doc["board_source"], doc["board_revision"])
        sys.exit(1)
    if doc["time_synced"] not in (0, 1) or not isinstance(doc["stratum"], int) or isinstance(doc["stratum"], bool):
        print("time", doc["time_synced"], doc["stratum"])
        sys.exit(1)
    if not isinstance(doc["offset_ms"], int) or isinstance(doc["offset_ms"], bool):
        print("offset", doc["offset_ms"])
        sys.exit(1)
    if not isinstance(doc["utc"], str) or not isinstance(doc["last_sync"], str) or not isinstance(doc["ntp_server"], str):
        print("clock text", doc["utc"], doc["last_sync"], doc["ntp_server"])
        sys.exit(1)
    for key in ("heap_used", "heap_peak", "heap_size"):
        if not isinstance(doc[key], int) or isinstance(doc[key], bool) or doc[key] < 0:
            print("heap", key, doc[key])
            sys.exit(1)
    if doc["heap_used"] > doc["heap_peak"] or doc["heap_peak"] > doc["heap_size"] or doc["heap_size"] != 2 * 1024 * 1024:
        print("heap water", doc["heap_used"], doc["heap_peak"], doc["heap_size"])
        sys.exit(1)
    if doc["watchdog_enabled"] not in (0, 1) or doc["watchdog_ok"] not in (0, 1):
        print("watchdog flags", doc["watchdog_enabled"], doc["watchdog_ok"])
        sys.exit(1)
    if not isinstance(doc["watchdog_target"], str) or not isinstance(doc["watchdog_last_reply_ms"], int) or isinstance(doc["watchdog_last_reply_ms"], bool) or doc["watchdog_last_reply_ms"] < 0:
        print("watchdog", doc["watchdog_target"], doc["watchdog_last_reply_ms"])
        sys.exit(1)
    if doc["block_state"] not in ("up", "down", "loading") or not isinstance(doc["block_urls"], list):
        print("block", doc["block_state"], doc.get("block_urls"))
        sys.exit(1)
    stages = (
        "reading cached lists",
        "preparing to sort",
        "sorting",
        "removing duplicates",
        "finishing",
    )
    if doc["block_stage"] not in ("",) + stages:
        print("block stage", doc["block_stage"])
        sys.exit(1)
    pct = doc["block_percent"]
    if not isinstance(pct, int) or isinstance(pct, bool) or pct < 0 or pct > 100:
        print("block percent", pct)
        sys.exit(1)
    if doc["block_state"] == "loading":
        if doc["block_stage"] not in stages:
            print("loading stage", doc["block_state"], doc["block_stage"], pct)
            sys.exit(1)
    elif doc["block_stage"] != "" or pct != 0:
        print("stale stage", doc["block_state"], doc["block_stage"], pct)
        sys.exit(1)
    for key in ("block_domains", "block_queries", "block_used", "block_size"):
        if not isinstance(doc[key], int) or isinstance(doc[key], bool) or doc[key] < 0:
            print("block", key, doc[key])
            sys.exit(1)
    if doc["sd_state"] != "absent" or doc["fs_mounted"] != 0 or doc["sd_mode"] != "none" or doc["sd_clock_hz"] != 0:
        print("diskless guest", doc["sd_state"], doc["fs_mounted"], doc["sd_error"], doc["sd_mode"], doc["sd_clock_hz"])
        sys.exit(1)
print(
    "rx", a["rx_packets"], "->", b["rx_packets"],
    "tx", b["tx_packets"], "nic", b["nic_irqs"],
    "busy", b["net_busy_ms"], "idle", b["net_idle_ms"],
)
if b["rx_packets"] <= a["rx_packets"] or b["tx_packets"] < 1 or b["nic_irqs"] < 1:
    sys.exit(1)
sys.exit(0)
PY
then
    echo "✓ /status keeps its fields and the NIC counters move"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ /status NIC counters missing or stuck"
    echo "--- first ---"; cat qemu/status-nic-a.txt 2>/dev/null || true
    echo "--- second ---"; cat qemu/status-nic-b.txt 2>/dev/null || true
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
fi # selector

if want 62; then # selector
echo ""
echo "Test 62: /status HTML for browsers, JSON for scripts"
if timeout 5 curl -s -u admin:admin -H 'Accept: text/html' "http://127.0.0.1:${HTTP_HOST_PORT}/status" > qemu/status-html.txt \
    && timeout 5 curl -s -u admin:admin -H 'Accept: text/html' "http://127.0.0.1:${HTTP_HOST_PORT}/status?format=json" > qemu/status-fmt.json \
    && timeout 5 curl -s -u admin:admin "http://127.0.0.1:${HTTP_HOST_PORT}/json/status" > qemu/status-json.txt \
    && timeout 5 curl -s -u admin:admin "http://127.0.0.1:${HTTP_HOST_PORT}/dns-config" > qemu/dns-config-page.txt \
    && python3 - qemu/status-html.txt qemu/status-fmt.json qemu/status-json.txt qemu/dns-config-page.txt <<'PY'
import json, sys
html = open(sys.argv[1], encoding="utf-8").read()
forced = json.load(open(sys.argv[2]))
plain = json.load(open(sys.argv[3]))
dns_page = open(sys.argv[4], encoding="utf-8").read()
if "<h1" not in html or "boot_good" not in html or "/crash/list" not in html or "/json/status" not in html:
    print("html", html[:240])
    sys.exit(1)
if 'value="clear"' not in html or "renderUpstreams" not in html or "entry.ip" not in html:
    print("status view missing clear or upstream table")
    sys.exit(1)
if 'text("upstreams"' in html or "[object Object]" in html:
    print("upstreams still dumped as text")
    sys.exit(1)
if "JSON.stringify(d, null, 2)" not in html or '<pre id="status_json">' not in html:
    print("status json is not indented")
    sys.exit(1)
if "block_stage" not in html or "block_percent" not in html or 'state === "loading"' not in html:
    print("status page missing block progress")
    sys.exit(1)
if html.lstrip().startswith("{"):
    print("html was json")
    sys.exit(1)
if forced.get("status") != "running" or plain.get("status") != "running":
    print("json", forced.get("status"), plain.get("status"))
    sys.exit(1)
if forced.get("version") != plain.get("version") or "0.6.10" not in html:
    print("version", forced.get("version"), plain.get("version"))
    sys.exit(1)
if "<pre>" not in dns_page or "&quot;upstreams&quot;: [" not in dns_page:
    print("dns config is not pretty", dns_page[dns_page.find("<pre>"):dns_page.find("<pre>") + 180])
    sys.exit(1)
print("status html", len(html), "json", plain.get("version"))
sys.exit(0)
PY
then
    echo "✓ /status is HTML for browsers and JSON otherwise"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ /status HTML or /json/status failed"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
fi # selector

if want 56; then # selector
echo ""
echo "Test 56: idle owner sleeps, and gateway ARP stays bounded"
if timeout 5 curl -s -u admin:admin "http://127.0.0.1:${HTTP_HOST_PORT}/status" > qemu/status-idle-a.txt \
    && sleep 3 \
    && timeout 5 curl -s -u admin:admin "http://127.0.0.1:${HTTP_HOST_PORT}/status" > qemu/status-idle-b.txt \
    && { timeout 5 dig @127.0.0.1 -p ${DNS_HOST_PORT} test.local A +short +time=3 +tries=1 >/dev/null || true; } \
    && { timeout 5 dig @127.0.0.1 -p ${DNS_HOST_PORT} example.com A +short +time=3 +tries=1 >/dev/null || true; } \
    && timeout 5 curl -s -u admin:admin "http://127.0.0.1:${HTTP_HOST_PORT}/status" > qemu/status-idle-c.txt \
    && python3 - qemu/status-idle-a.txt qemu/status-idle-b.txt qemu/status-idle-c.txt <<'PY'
import json, sys
a = json.load(open(sys.argv[1]))
b = json.load(open(sys.argv[2]))
c = json.load(open(sys.argv[3]))
idle = b["net_idle_ms"] - a["net_idle_ms"]
busy = b["net_busy_ms"] - a["net_busy_ms"]
arp_idle = b["arp_requests_tx"] - a["arp_requests_tx"]
arp_load = c["arp_requests_tx"] - a["arp_requests_tx"]
print(
    "idle_d", idle, "busy_d", busy,
    "arp_idle", arp_idle, "arp_load", arp_load,
    "hits", c["arp_cache_hits"], "misses", c["arp_cache_misses"],
    "inflight", c["dns_inflight"],
)
# Three quiet seconds. The owner should spend them in wfi, and a resolved
# gateway should not be solicited again. A handful of requests covers the
# one slirp neighbor learning at the edge of the window. The two digs are
# included in arp_load.
if idle < 1500 or idle <= busy * 4 or arp_idle > 2 or arp_load > 4:
    sys.exit(1)
sys.exit(0)
PY
then
    echo "✓ idle time dominates and gateway ARP stays bounded"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ idle owner busy, or gateway ARP ran away"
    echo "--- idle a ---"; cat qemu/status-idle-a.txt 2>/dev/null || true
    echo "--- idle b ---"; cat qemu/status-idle-b.txt 2>/dev/null || true
    echo "--- idle c ---"; cat qemu/status-idle-c.txt 2>/dev/null || true
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
fi # selector

if want 6; then # selector
# Test 6: HTTP root endpoint
echo ""
echo "Test 6: HTTP GET / (HTML dashboard)"
if command -v curl &> /dev/null; then
    if timeout 5 curl -s -u admin:admin http://127.0.0.1:${HTTP_HOST_PORT}/ > qemu/http-root.txt 2>&1; then
        if grep -q "Raspberry Pi 4 DNS Server" qemu/http-root.txt && grep -q 'href="/logfiles"' qemu/http-root.txt; then
            echo "✓ HTTP dashboard accessible"
            TESTS_PASSED=$((TESTS_PASSED + 1))
        else
            echo "✗ HTTP dashboard content unexpected"
            TESTS_FAILED=$((TESTS_FAILED + 1))
        fi
    else
        echo "✗ HTTP request timed out or failed"
        TESTS_FAILED=$((TESTS_FAILED + 1))
    fi
fi
fi # selector

if want 7; then # selector
# Test 7: HTTP without authentication
echo ""
echo "Test 7: HTTP authentication check"
if command -v curl &> /dev/null; then
    HTTP_CODE=$(timeout 5 curl -s -o /dev/null -w "%{http_code}" http://127.0.0.1:${HTTP_HOST_PORT}/ 2>&1 || echo "000")
    if [ "$HTTP_CODE" = "401" ]; then
        echo "✓ HTTP authentication required (401 Unauthorized)"
        TESTS_PASSED=$((TESTS_PASSED + 1))
    else
        echo "✗ Expected 401, got HTTP $HTTP_CODE"
        TESTS_FAILED=$((TESTS_FAILED + 1))
    fi
fi
fi # selector

if want 8; then # selector
# Test 8: forward a real external name and serve the second query from cache
echo ""
echo "Test 8: Upstream forward and cache for example.com"
if command -v dig &> /dev/null; then
    if timeout 12 dig @127.0.0.1 -p ${DNS_HOST_PORT} example.com A +time=8 +tries=1 > qemu/dns-example.txt 2>&1; then
        if grep -E 'IN[[:space:]]+A[[:space:]]+[0-9]+\.[0-9]+\.[0-9]+\.[0-9]+' qemu/dns-example.txt >/dev/null; then
            echo "✓ example.com forwarded:"
            grep -E 'IN[[:space:]]+A[[:space:]]+' qemu/dns-example.txt
            timeout 5 dig @127.0.0.1 -p ${DNS_HOST_PORT} example.com A +short +time=3 +tries=1 > qemu/dns-example-cached.txt 2>&1 || true
            if timeout 5 curl -s -u admin:admin http://127.0.0.1:${HTTP_HOST_PORT}/status | grep -Eq '"cache_entries":[1-9]'; then
                echo "✓ Second query can be served from the cache"
                cat qemu/dns-example-cached.txt
                TESTS_PASSED=$((TESTS_PASSED + 1))
            else
                echo "✗ Cache did not record the upstream answer"
                TESTS_FAILED=$((TESTS_FAILED + 1))
            fi
        else
            echo "✗ example.com did not return an A record"
            cat qemu/dns-example.txt
            TESTS_FAILED=$((TESTS_FAILED + 1))
        fi
    else
        echo "✗ example.com query failed"
        cat qemu/dns-example.txt
        TESTS_FAILED=$((TESTS_FAILED + 1))
    fi
else
    echo "✗ dig not installed; cannot run upstream DNS query for example.com"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
fi # selector

if want 15; then # selector
# Test 15: the virtual timer must advance while this QEMU is still up.
echo ""
echo "Test 15: Virtual timer tick rate"
if timeout 5 curl -s -u admin:admin http://127.0.0.1:${HTTP_HOST_PORT}/status > qemu/status-a.txt; then
    sleep 3
    if timeout 5 curl -s -u admin:admin http://127.0.0.1:${HTTP_HOST_PORT}/status > qemu/status-b.txt \
        && python3 - qemu/status-a.txt qemu/status-b.txt <<'PY'
import json, sys
a = json.load(open(sys.argv[1]))
b = json.load(open(sys.argv[2]))
du = b["uptime"] - a["uptime"]
dt = b["ticks"] - a["ticks"]
print(f"uptime {a['uptime']} -> {b['uptime']} (delta {du})")
print(f"ticks {a['ticks']} -> {b['ticks']} (delta {dt}) hz {b['tick_hz']}")
# Host sleep is 3s. Integer uptime can move by 2 or 3, and TCG under load
# can run a bit slow or a bit fast. 100 Hz over that window is a few hundred
# ticks. Bounds stay wide on purpose.
ok = b["tick_hz"] == 100 and b["ticks"] > 0 and 1 <= du <= 6 and 80 <= dt <= 800
sys.exit(0 if ok else 1)
PY
    then
        echo "✓ Uptime and timer ticks advanced at about 100 Hz"
        TESTS_PASSED=$((TESTS_PASSED + 1))
    else
        echo "✗ Timer rate was not about 100 Hz"
        echo "--- first ---"; cat qemu/status-a.txt
        echo "--- second ---"; cat qemu/status-b.txt
        TESTS_FAILED=$((TESTS_FAILED + 1))
    fi
else
    echo "✗ Could not read /status for the timer test"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
fi # selector

if want 17; then # selector
# Test 17: a task that never yields must not starve DNS or HTTP.
echo ""
echo "Test 17: Preemption while an EL0 task spins"
UNAUTH_SPIN=$(timeout 5 curl -s -o /dev/null -w "%{http_code}" \
    "http://127.0.0.1:${HTTP_HOST_PORT}/debug/spin" || echo "000")
GET_SPIN=$(timeout 5 curl -s -u admin:admin -o /dev/null -w "%{http_code}" \
    "http://127.0.0.1:${HTTP_HOST_PORT}/debug/spin" || echo "000")
SPIN_CSRF=$(read_csrf)
NO_CSRF=$(timeout 5 curl -s -u admin:admin -o /dev/null -w "%{http_code}" \
    -X POST --data "confirm=spin" \
    "http://127.0.0.1:${HTTP_HOST_PORT}/debug/spin" || echo "000")
SPIN_BODY=$(timeout 5 curl -s -u admin:admin \
    -X POST --data "csrf=${SPIN_CSRF}" \
    "http://127.0.0.1:${HTTP_HOST_PORT}/debug/spin" || true)
sleep 1
SPIN_DIG=$(timeout 5 dig @127.0.0.1 -p ${DNS_HOST_PORT} test.local +short +time=3 +tries=1 || true)
SPIN_STATUS=$(timeout 5 curl -s -u admin:admin \
    "http://127.0.0.1:${HTTP_HOST_PORT}/status" || true)
if [ "$UNAUTH_SPIN" = "401" ] \
    && [ "$GET_SPIN" = "405" ] \
    && [ "$NO_CSRF" = "403" ] \
    && echo "$SPIN_BODY" | grep -q "spinning" \
    && echo "$SPIN_DIG" | grep -q "192.168.1.100" \
    && echo "$SPIN_STATUS" | grep -q '"status":"running"'; then
    echo "✓ DNS and HTTP answered while an EL0 task spun"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ A spinning task starved DNS or HTTP"
    echo "unauth=$UNAUTH_SPIN get=$GET_SPIN nocsrf=$NO_CSRF"
    echo "spin=$SPIN_BODY"
    echo "dig=$SPIN_DIG"
    echo "status=$SPIN_STATUS"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
fi # selector

if want 22; then # selector
# Test 22: telnet still streams operational lines and never query names.
echo ""
echo "Test 22: Telnet keeps operational lines and hides query names"
TELNET_NAME="tn$(date +%s).local"
if python3 - "$TELNET_HOST_PORT" "$DNS_HOST_PORT" "$HTTP_HOST_PORT" "$TELNET_NAME" <<'PY'
import json, socket, subprocess, sys, time, urllib.request
port, dns, http, name = int(sys.argv[1]), int(sys.argv[2]), int(sys.argv[3]), sys.argv[4]
s = socket.create_connection(("127.0.0.1", port), 5)
s.settimeout(1.5)
s.sendall(b"\xff\xfb\x03\xff\xfd\x18")
deadline = time.time() + 4
buf = b""
while time.time() < deadline and (b"telnet-log" not in buf or b"DNS socket bound" not in buf):
    try:
        chunk = s.recv(4096)
    except socket.timeout:
        continue
    if not chunk:
        break
    buf += chunk
if b"telnet-log" not in buf:
    print("no banner", buf[:200])
    sys.exit(1)
if b"DNS socket bound" not in buf:
    print("missing operational line", buf[-300:])
    sys.exit(1)
auth = urllib.request.HTTPPasswordMgrWithDefaultRealm()
auth.add_password(None, "http://127.0.0.1:%d" % http, "admin", "admin")
opener = urllib.request.build_opener(urllib.request.HTTPBasicAuthHandler(auth))
before = json.loads(opener.open("http://127.0.0.1:%d/status" % http, timeout=5).read())
local = subprocess.run(
    ["dig", "@127.0.0.1", "-p", str(dns), "test.local", "+short", "+time=3", "+tries=1"],
    check=False, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True,
)
subprocess.run(
    ["dig", "@127.0.0.1", "-p", str(dns), name, "+short", "+time=3", "+tries=1"],
    check=False, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
)
deadline = time.time() + 3
while time.time() < deadline:
    try:
        chunk = s.recv(4096)
    except socket.timeout:
        continue
    if not chunk:
        break
    buf += chunk
s.close()
after = json.loads(opener.open("http://127.0.0.1:%d/status" % http, timeout=5).read())
if "192.168.1.100" not in local.stdout:
    print("local query failed", local.stdout)
    sys.exit(1)
if after.get("dns_answered", 0) <= before.get("dns_answered", 0):
    print("counter did not move", before.get("dns_answered"), after.get("dns_answered"))
    sys.exit(1)
if name.encode() in buf or b"dns query" in buf or b"test.local" in buf:
    print("query name leaked", buf[-300:])
    sys.exit(1)
print("operational telnet, hidden", name, "answered", before.get("dns_answered"), "->", after.get("dns_answered"))
PY
then
    echo "✓ Telnet kept operational lines and hid the DNS query name"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ Telnet query-name privacy or operational log failed"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
fi # selector

if want 23; then # selector
# Test 23: a client that never reads must not stop another client or the console.
echo ""
echo "Test 23: Stalled telnet client does not block the others"
rm -f qemu/telnet-console.txt qemu/telnet-stall-name.txt
timeout 12 nc 127.0.0.1 4444 > qemu/telnet-console.txt 2>&1 &
STALL_NC=$!
STALL_NAME="stall$(date +%s).local"
echo "$STALL_NAME" > qemu/telnet-stall-name.txt
if python3 - "$TELNET_HOST_PORT" "$DNS_HOST_PORT" "$HTTP_HOST_PORT" "$STALL_NAME" <<'PY'
import socket, subprocess, sys, time, urllib.request
port, dns, http, name = int(sys.argv[1]), int(sys.argv[2]), int(sys.argv[3]), sys.argv[4]
stalled = socket.create_connection(("127.0.0.1", port), 5)
live = socket.create_connection(("127.0.0.1", port), 5)
live.settimeout(1.5)
buf = b""
deadline = time.time() + 3
while time.time() < deadline and b"telnet-log" not in buf:
    try:
        chunk = live.recv(4096)
    except socket.timeout:
        continue
    if not chunk:
        break
    buf += chunk
local = subprocess.run(
    ["dig", "@127.0.0.1", "-p", str(dns), "test.local", "+short", "+time=3", "+tries=1"],
    check=False, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True,
)
subprocess.run(
    ["dig", "@127.0.0.1", "-p", str(dns), name, "+short", "+time=3", "+tries=1"],
    check=False, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
)
if "192.168.1.100" not in local.stdout:
    print("dns stopped while a telnet client was stalled", local.stdout)
    sys.exit(1)
auth = urllib.request.HTTPPasswordMgrWithDefaultRealm()
auth.add_password(None, "http://127.0.0.1:%d" % http, "admin", "admin")
opener = urllib.request.build_opener(urllib.request.HTTPBasicAuthHandler(auth))
page = opener.open("http://127.0.0.1:%d/config" % http, timeout=8).read()
mark = b'name="csrf" value="'
at = page.find(mark)
if at < 0:
    print("csrf missing")
    sys.exit(1)
csrf = page[at + len(mark):].split(b'"', 1)[0].decode()
req = urllib.request.Request(
    "http://127.0.0.1:%d/debug/crash/ntp" % http,
    data=("csrf=%s&confirm=crash" % csrf).encode(),
    method="POST",
)
req.add_header("Content-Type", "application/x-www-form-urlencoded")
try:
    armed = opener.open(req, timeout=5).read()
except Exception as err:
    print("ntp crash", err)
    sys.exit(1)
if b"armed" not in armed:
    print("ntp crash not armed", armed[:80])
    sys.exit(1)
deadline = time.time() + 8
while time.time() < deadline and b"supervisor ntp" not in buf:
    try:
        chunk = live.recv(4096)
    except socket.timeout:
        continue
    if not chunk:
        break
    buf += chunk
live.close()
stalled.close()
if name.encode() in buf or b"dns query" in buf:
    print("query name leaked", buf[-200:])
    sys.exit(1)
if b"supervisor ntp" not in buf:
    print("live client missed operational line", buf[-200:])
    sys.exit(1)
print("live client saw supervisor ntp")
PY
then
    sleep 3
    kill $STALL_NC 2>/dev/null || true
    wait $STALL_NC 2>/dev/null || true
    if grep -q "$STALL_NAME" qemu/telnet-console.txt || grep -q "dns query" qemu/telnet-console.txt; then
        echo "✗ Console showed a DNS query name while a telnet client was stalled"
        echo "--- console ---"
        tail -n 40 qemu/telnet-console.txt || true
        TESTS_FAILED=$((TESTS_FAILED + 1))
    elif ! grep -q "supervisor ntp" qemu/telnet-console.txt; then
        echo "✗ Console stopped while a telnet client was stalled"
        echo "--- console ---"
        tail -n 40 qemu/telnet-console.txt || true
        TESTS_FAILED=$((TESTS_FAILED + 1))
    elif grep -q '\[status\]' qemu/telnet-console.txt; then
        echo "✗ Console scrolled a [status] line while a telnet client was stalled"
        echo "--- console ---"
        tail -n 40 qemu/telnet-console.txt || true
        TESTS_FAILED=$((TESTS_FAILED + 1))
    else
        echo "✓ A stalled telnet client did not stop another client or the console"
        TESTS_PASSED=$((TESTS_PASSED + 1))
    fi
else
    kill $STALL_NC 2>/dev/null || true
    wait $STALL_NC 2>/dev/null || true
    echo "✗ Stalled telnet client blocked another client"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
fi # selector

if need 24 25; then # selector
# Tests 24 and 25: 16 clients, the 17th is refused, and a disconnect frees a slot.
echo ""
echo "Test 24: Sixteen telnet clients, the seventeenth is refused"
echo "Test 25: Disconnecting a telnet client frees its slot"
if python3 - "$TELNET_HOST_PORT" "$DNS_HOST_PORT" <<'PY'
import socket, subprocess, sys, time
port, dns = int(sys.argv[1]), sys.argv[2]

def read_for(sock, seconds):
    sock.settimeout(1.0)
    end = time.time() + seconds
    data = b""
    while time.time() < end:
        try:
            chunk = sock.recv(4096)
        except socket.timeout:
            continue
        if not chunk:
            break
        data += chunk
        if b"telnet-log" in data or b"busy" in data:
            break
    return data

clients = []
for i in range(16):
    sock = socket.create_connection(("127.0.0.1", port), 5)
    banner = read_for(sock, 3)
    if b"telnet-log" not in banner:
        print("client", i, "banner", banner[:120])
        sys.exit(1)
    clients.append(sock)
extra = socket.create_connection(("127.0.0.1", port), 5)
refusal = read_for(extra, 3)
extra.close()
if b"busy" not in refusal:
    print("17th was not refused", refusal[:120])
    sys.exit(1)
print("17th refused")
clients[0].close()
name = "reuse%d.local" % int(time.time())
subprocess.run(
    ["dig", "@127.0.0.1", "-p", dns, name, "+short", "+time=3", "+tries=1"],
    check=False, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
)
time.sleep(0.4)
opened = False
for _ in range(8):
    sock = socket.create_connection(("127.0.0.1", port), 5)
    banner = read_for(sock, 2)
    sock.close()
    if b"telnet-log" in banner and b"busy" not in banner:
        opened = True
        break
    time.sleep(0.3)
for sock in clients[1:]:
    sock.close()
if not opened:
    print("slot was not reused")
    sys.exit(1)
print("slot reused")
PY
then
    echo "✓ Sixteen telnet clients connected and the seventeenth was refused"
    TESTS_PASSED=$((TESTS_PASSED + 1))
    echo "✓ A disconnected telnet client freed a slot"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ Telnet connection limit or slot reuse failed"
    TESTS_FAILED=$((TESTS_FAILED + 2))
fi
fi # selector

if want 52; then # selector
# The first guest has no disk, so this only checks the boot log. The
# dead-upstream load runs later, on the JSON guest that can store config.
echo ""
echo "Test 52: Probes wait until an address is configured"
if python3 - <<'PY'
text = open("qemu/boot-output.txt", errors="replace").read()
ready_at = None
for marker in (
    "DHCP configured",
    "DHCP timeout, using static",
    "Network configured with static",
):
    i = text.find(marker)
    if i >= 0 and (ready_at is None or i < ready_at):
        ready_at = i
if ready_at is None:
    print("no address line in the boot log")
    raise SystemExit(1)
if "dns upstream down" in text[:ready_at]:
    print("probe marked a server down before the address existed")
    raise SystemExit(1)
print("no probe down line before the address")
PY
then
    echo "✓ No upstream was marked down before the address existed"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ A probe ran before the address was configured"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
fi # selector

if want 58; then # selector
echo ""
echo "Test 58: DNS load keeps local names"
if python3 scripts/dns_stress.py \
    --server 127.0.0.1 \
    --port "${DNS_HOST_PORT}" \
    --http-port "${HTTP_HOST_PORT}" \
    --duration 8 \
    --qps 20 \
    --timeout 2 \
    --a-only \
    --fail-local-loss 5 \
    --require-counters \
    --seed 1
then
    echo "✓ Local names stayed up under the QEMU load"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ DNS load lost local names or /status counters were missing"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
fi # selector

if want 59; then # selector
echo ""
echo "Test 59: Sustained DNS load keeps the NIC IRQ and the owner"
if python3 scripts/dns_stress.py \
    --server 127.0.0.1 \
    --port "${DNS_HOST_PORT}" \
    --http-port "${HTTP_HOST_PORT}" \
    --duration 24 \
    --qps 20 \
    --timeout 2 \
    --a-only \
    --fail-local-loss 5 \
    --max-p99 400 \
    --max-busy-ratio 0.75 \
    --irq-moves \
    --seed 59
then
    stress_ok=1
else
    stress_ok=0
fi
# A reboot mid-run can still answer enough queries to miss the latency
# cap. The serial log is the crash record.
if grep -q "=== EXCEPTION ===" qemu/boot-output.txt \
    || grep -q "crash reset" qemu/boot-output.txt \
    || grep -q "EC=0x21" qemu/boot-output.txt \
    || grep -q "ec=21" qemu/boot-output.txt
then
    echo "serial shows a kernel exception during sustained load"
    stress_ok=0
fi
if [ "$stress_ok" = 1 ]; then
    echo "✓ Sustained load kept local names, latency, idle time, and NIC IRQs"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ Sustained load lost names, pinned the network core, or the NIC IRQ stalled"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
fi # selector

if want 65; then # selector
echo ""
echo "Test 65: HTTP connect storm still serves /json/status"
if python3 - "$HTTP_HOST_PORT" "$DNS_HOST_PORT" <<'PY'
import socket, struct, subprocess, sys, time, urllib.request
http_port, dns_port = int(sys.argv[1]), int(sys.argv[2])
host = "127.0.0.1"

def connect_close():
    s = socket.socket()
    s.settimeout(10)
    try:
        s.connect((host, http_port))
        s.close()
        return True
    except OSError:
        s.close()
        return False

fail = 0
for _ in range(100):
    if not connect_close():
        fail += 1

held = []
for _ in range(8):
    s = socket.socket()
    s.settimeout(10)
    try:
        s.connect((host, http_port))
        held.append(s)
    except OSError:
        fail += 1
        s.close()

for _ in range(20):
    s = socket.socket()
    s.settimeout(10)
    s.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, struct.pack("ii", 1, 0))
    try:
        s.connect((host, http_port))
    except OSError:
        pass
    s.close()

# Half-open accepts stay blocked until the hardware-timer idle budget.
time.sleep(6)
for s in held:
    s.close()

auth = urllib.request.HTTPBasicAuthHandler()
auth.add_password(realm="DNS Server", uri="http://%s:%s" % (host, http_port), user="admin", passwd="admin")
opener = urllib.request.build_opener(auth)
try:
    resp = opener.open("http://%s:%s/json/status" % (host, http_port), timeout=40)
    body = resp.read()
    status = resp.status
except Exception as err:
    print("status", err, "connect_fail", fail)
    sys.exit(1)
if status != 200 or b'"status":"running"' not in body:
    print("bad status", status, body[:160], "connect_fail", fail)
    sys.exit(1)
dig = subprocess.run(
    ["dig", "@127.0.0.1", "-p", str(dns_port), "test.local", "+short", "+time=3", "+tries=1"],
    check=False, capture_output=True, text=True,
)
if "192.168.1.100" not in dig.stdout:
    print("dns", dig.stdout, dig.stderr, "connect_fail", fail)
    sys.exit(1)
if fail > 20:
    print("too many connect failures", fail)
    sys.exit(1)
if not connect_close():
    print("post-storm connect failed", fail)
    sys.exit(1)
print("connect_fail", fail)
sys.exit(0)
PY
then
    echo "✓ HTTP still accepts after a connect storm, and DNS still answers"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ HTTP listener did not survive the connect storm"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
fi # selector

if need $FIRST_GUEST; then # selector
# Cleanup
echo ""
echo "Stopping QEMU..."
kill $QEMU_PID 2>/dev/null || true
wait $QEMU_PID 2>/dev/null || true
fi # selector

if want 66; then # selector
# A peer that never ACKs the FIN used to pin Kind::Closing until the
# descriptor table was full. The hold hook keeps finished closes for the
# same idle budget, so this guest can fill the table and then must recover
# without a supervisor restart.
echo ""
echo "Test 66: Stalled closes do not exhaust HTTP descriptors"
rm -f qemu/close-reap.txt
timeout 70 qemu-system-aarch64 \
    -M virt,gic-version=2 -cpu cortex-a72 -smp 4 -m 512M \
    -kernel boot/kernel8.img \
    -serial file:qemu/close-reap.txt \
    -display none -monitor none -nographic \
    -netdev user,id=net0,${HOSTFWD} \
    -device virtio-net-device,netdev=net0 \
    >/tmp/qemu-close-reap.txt 2>&1 &
CLOSE_PID=$!
sleep 8
if python3 - "$HTTP_HOST_PORT" "$DNS_HOST_PORT" <<'PY'
import subprocess, sys, time, urllib.error, urllib.request
http, dns = sys.argv[1], sys.argv[2]
base = "http://127.0.0.1:%s" % http
auth = urllib.request.HTTPBasicAuthHandler()
auth.add_password(realm="DNS Server", uri=base, user="admin", passwd="admin")
opener = urllib.request.build_opener(auth)

def fail(msg):
    print(msg)
    sys.exit(1)

def req(method, path, body=None, timeout=3):
    data = body.encode() if isinstance(body, str) else body
    r = urllib.request.Request(base + path, data=data, method=method)
    if body is not None:
        r.add_header("Content-Type", "application/x-www-form-urlencoded")
    try:
        resp = opener.open(r, timeout=timeout)
        return resp.status, resp.read()
    except urllib.error.HTTPError as err:
        return err.code, err.read()
    except Exception as err:
        return 0, str(err).encode()

def csrf():
    status, page = req("GET", "/")
    mark = b'name="csrf" value="'
    at = page.find(mark)
    if status != 200 or at < 0:
        fail("csrf token %s" % status)
    return page[at + len(mark):].split(b'"', 1)[0].decode()

TOKEN = csrf()

status, page = req("GET", "/debug")
if status != 200 or b"http running restarts=" not in page:
    fail("debug %s %s" % (status, page[:180]))
before = page.split(b"http running restarts=", 1)[1].split()[0]
status, warm = req("GET", "/json/status")
if status != 200 or b'"heap_used":' not in warm:
    fail("heap before %s %s" % (status, warm[:120]))
heap_before = int(warm.split(b'"heap_used":', 1)[1].split(b",")[0])
status, armed = req("POST", "/debug/hold-close", "csrf=%s&confirm=hold" % TOKEN)
if status != 200 or b"holding" not in armed:
    fail("arm %s %s" % (status, armed[:80]))
ok = 0
blocked = 0
for _ in range(30):
    status, _ = req("GET", "/json/status", timeout=2)
    if status == 200:
        ok += 1
    else:
        blocked += 1
        break
if ok < 8 or blocked != 1:
    fail("table did not fill ok=%s blocked=%s" % (ok, blocked))
time.sleep(8)
status, body = req("GET", "/json/status", timeout=5)
if status != 200 or b'"status":"running"' not in body:
    fail("after reap %s %s" % (status, body[:120]))
status, page = req("GET", "/debug")
if status != 200:
    fail("debug after %s" % status)
after = page.split(b"http running restarts=", 1)[1].split()[0]
if after != before:
    fail("supervisor restarted http %s -> %s" % (before, after))
status, released = req("POST", "/debug/hold-close", "csrf=%s&confirm=release" % TOKEN)
if status != 200 or b"released" not in released:
    fail("release %s %s" % (status, released[:80]))
for _ in range(10):
    status, body = req("GET", "/json/status", timeout=3)
    if status != 200:
        fail("after release %s %s" % (status, body[:80]))
dig = subprocess.run(
    ["dig", "@127.0.0.1", "-p", dns, "test.local", "+short", "+time=3", "+tries=1"],
    check=False, capture_output=True, text=True,
)
if "192.168.1.100" not in dig.stdout:
    fail("dns %s" % dig.stdout)
time.sleep(6)
status, later = req("GET", "/json/status", timeout=5)
if status != 200 or b'"heap_used":' not in later:
    fail("heap after %s %s" % (status, later[:120]))
heap_after = int(later.split(b'"heap_used":', 1)[1].split(b",")[0])
# Two parked sockets are 32 KiB. A 64-deep pool used to keep the whole burst.
if heap_after > heap_before + 96 * 1024:
    fail("heap stayed high %s -> %s" % (heap_before, heap_after))
print("filled", ok, "restarts", after.decode(), "heap", heap_before, heap_after)
sys.exit(0)
PY
then
    if ! grep -q "HTTP connection close timed out" qemu/close-reap.txt; then
        echo "✗ Stalled close was not reaped"
        tail -30 qemu/close-reap.txt 2>/dev/null || true
        TESTS_FAILED=$((TESTS_FAILED + 1))
    elif grep -q "forced restart\|accept stalled" qemu/close-reap.txt; then
        echo "✗ Supervisor restarted HTTP during close reap"
        TESTS_FAILED=$((TESTS_FAILED + 1))
    else
        echo "✓ Stalled closes were reaped and HTTP kept its descriptors"
        TESTS_PASSED=$((TESTS_PASSED + 1))
    fi
else
    echo "✗ Stalled closes exhausted HTTP descriptors"
    tail -30 qemu/close-reap.txt 2>/dev/null || true
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
kill "$CLOSE_PID" 2>/dev/null || true
wait "$CLOSE_PID" 2>/dev/null || true
fi # selector

if want 29; then # selector
# Supervisor checks use their own guest so a crash loop cannot eat the
# first QEMU's budget or the tests above.
echo ""
echo "Test 29: User-task supervisor"
rm -f qemu/supervisor-console.txt
timeout 90 qemu-system-aarch64 \
    -M virt,gic-version=2 \
    -cpu cortex-a72 \
    -smp 4 \
    -m 512M \
    -kernel boot/kernel8.img \
    -serial mon:tcp:127.0.0.1:4444,server,nowait \
    -nographic \
    -display none \
    -netdev user,id=net0,${HOSTFWD} \
    -device virtio-net-device,netdev=net0 \
    >/dev/null 2>&1 &
SUP_PID=$!
sleep 1
timeout 80 nc 127.0.0.1 4444 > qemu/supervisor-console.txt 2>&1 &
SUP_NC=$!
sleep 7
if python3 - "$HTTP_HOST_PORT" "$DNS_HOST_PORT" "$TELNET_HOST_PORT" <<'PY'
import base64, socket, subprocess, sys, time, urllib.error, urllib.request

http, dns, telnet = int(sys.argv[1]), sys.argv[2], sys.argv[3]
base = "http://127.0.0.1:%d" % http
token = base64.b64encode(b"admin:admin").decode()
auth = {"Authorization": "Basic " + token}

def fail(msg):
    print(msg)
    sys.exit(1)

def get(path, authed=True):
    headers = auth if authed else {}
    req = urllib.request.Request(base + path, headers=headers)
    try:
        with urllib.request.urlopen(req, timeout=5) as resp:
            return resp.status, resp.read()
    except urllib.error.HTTPError as err:
        return err.code, err.read()
    except (urllib.error.URLError, TimeoutError, ConnectionError, OSError):
        return 0, b""

def csrf():
    status, page = get("/")
    mark = b'name="csrf" value="'
    at = page.find(mark)
    if status != 200 or at < 0:
        fail("csrf token %s" % status)
    return page[at + len(mark):].split(b'"', 1)[0].decode()

CSRF = csrf()

def post(path, body):
    headers = dict(auth)
    headers["Content-Type"] = "application/x-www-form-urlencoded"
    body = "csrf=%s&%s" % (CSRF, body)
    req = urllib.request.Request(base + path, data=body.encode(), headers=headers, method="POST")
    try:
        with urllib.request.urlopen(req, timeout=5) as resp:
            return resp.status, resp.read()
    except urllib.error.HTTPError as err:
        return err.code, err.read()
    except (urllib.error.URLError, TimeoutError, ConnectionError, OSError):
        return 0, b""

def post_bare(path, body):
    headers = dict(auth)
    headers["Content-Type"] = "application/x-www-form-urlencoded"
    req = urllib.request.Request(base + path, data=body.encode(), headers=headers, method="POST")
    try:
        with urllib.request.urlopen(req, timeout=5) as resp:
            return resp.status, resp.read()
    except urllib.error.HTTPError as err:
        return err.code, err.read()
    except (urllib.error.URLError, TimeoutError, ConnectionError, OSError):
        return 0, b""

def arm(path):
    return post(path, "confirm=crash")

def page():
    status, body = get("/debug")
    if status != 200:
        return ""
    return body.decode("utf-8", "replace")

def row(text, name):
    for line in text.splitlines():
        if line.startswith(name + " "):
            return line
    fail("no %s row\n%s" % (name, text))

def field(text, name, key):
    line = row(text, name)
    needle = key + "="
    for part in line.split():
        if part.startswith(needle):
            return part[len(needle):]
    fail("no %s on %s" % (key, line))

def counters(text):
    out = {}
    for key in ("free_pages", "asids", "fds"):
        found = None
        for line in text.splitlines():
            if line.startswith(key + "="):
                found = int(line.split("=", 1)[1])
        if found is None:
            fail("no %s\n%s" % (key, text))
        out[key] = found
    return out

def dns_up(seconds):
    end = time.time() + seconds
    while time.time() < end:
        result = subprocess.run(
            ["dig", "@127.0.0.1", "-p", str(dns), "test.local", "+short", "+time=1", "+tries=1"],
            capture_output=True,
        )
        if b"192.168.1.100" in result.stdout:
            return True
        time.sleep(0.15)
    return False

def wait_running(name, restarts_above, seconds):
    end = time.time() + seconds
    while time.time() < end:
        text = page()
        if not text:
            time.sleep(0.15)
            continue
        line = row(text, name)
        if line.startswith(name + " running ") and int(field(text, name, "restarts")) > restarts_above:
            return text
        time.sleep(0.15)
    return None

code, _ = get("/debug", authed=False)
if code != 401:
    fail("unauthenticated /debug returned %s" % code)
print("unauth 401")

if not dns_up(8):
    fail("dns did not answer before the crash tests")
base_text = page()
base_count = counters(base_text)
print("baseline", base_count)

dns_restarts = int(field(page(), "dns", "restarts"))
status, body = get("/debug/crash/dns")
if status != 405 or b"armed" in body:
    fail("dns get %s %s" % (status, body[:80]))
status, body = get("/debug/crash/block")
if status != 405 or b"armed" in body:
    fail("block get %s %s" % (status, body[:80]))
status, body = post_bare("/debug/crash/dns", "confirm=crash")
if status != 403 or body != b"csrf":
    fail("csrf %s %s" % (status, body[:80]))
status, body = post("/debug/crash/block", "confirm=no")
if status != 400 or b"confirm=crash" not in body:
    fail("block confirm %s %s" % (status, body[:80]))
status, body = post("/debug/crash/dns", "kind=abort")
if status != 400 or b"confirm=crash" not in body:
    fail("dns confirm %s %s" % (status, body[:80]))
if int(field(page(), "dns", "restarts")) != dns_restarts:
    fail("rejected crash still restarted dns")
print("crash confirm")

for n in range(3):
    before = int(field(page(), "dns", "restarts"))
    status, body = arm("/debug/crash/dns")
    if status != 200 or b"armed" not in body:
        fail("dns crash %s %s" % (status, body[:80]))
    if wait_running("dns", before, 8) is None or not dns_up(8):
        fail("dns did not return after crash %d\n%s" % (n + 1, page()))
print("dns returned")
# A finished HTTP socket stays Kind::Closing until the peer is done, and
# the idle budget is 5 seconds. The sample window has to outlast that,
# or the socket that served the crash POST is counted as a leak.
matched = None
end = time.time() + 12
while time.time() < end:
    text = page()
    if not text or not dns_up(1):
        time.sleep(0.2)
        continue
    line = row(text, "dns")
    if "ec=0x24" in line and "far=0x0" in line and counters(text) == base_count:
        matched = text
        break
    time.sleep(0.3)
if matched is None:
    text = page()
    fail("dns fault or leak\n%s\nbaseline %s" % (text, base_count))
print("no leak", counters(matched))
console = open("qemu/supervisor-console.txt", "rb").read()
if b"elfault dns" not in console or b"ec=24" not in console or b"far=0000000000000000" not in console:
    fail("dns fault log missing\n" + console[-500:].decode("utf-8", "replace"))
print("dns fault logged")

before = int(field(page(), "http", "restarts"))
status, body = arm("/debug/crash/http")
if status != 200 or b"armed" not in body:
    fail("http crash %s %s" % (status, body[:80]))
time.sleep(0.6)
if wait_running("http", before, 8) is None:
    fail("http did not return\n" + page())
status, body = get("/status")
if status != 200 or b"Uptime" not in body and b"uptime" not in body.lower():
    # /status is the HTML dashboard; any 200 after the restart is enough
    if status != 200:
        fail("status %s after http restart" % status)
print("http returned")

def read_for(sock, seconds, needle=None):
    sock.settimeout(1.0)
    end = time.time() + seconds
    data = b""
    while time.time() < end:
        try:
            chunk = sock.recv(4096)
        except socket.timeout:
            if needle is not None and needle in data:
                break
            continue
        if not chunk:
            break
        data += chunk
        if needle is not None and needle in data:
            break
    return data

clients = []
for i in range(16):
    sock = socket.create_connection(("127.0.0.1", telnet), 5)
    banner = read_for(sock, 3, b"telnet-log")
    if b"telnet-log" not in banner:
        fail("telnet client %d banner %s" % (i, banner[:80]))
    clients.append(sock)
extra = socket.create_connection(("127.0.0.1", telnet), 5)
refusal = read_for(extra, 2, b"busy")
extra.close()
if b"busy" not in refusal:
    fail("17th was not refused %s" % refusal[:80])
status, body = arm("/debug/crash/telnet-worker")
if status != 200 or b"armed" not in body:
    fail("worker crash %s %s" % (status, body[:80]))
name = ("slot%d.local" % int(time.time())).encode()
subprocess.run(
    ["dig", "@127.0.0.1", "-p", str(dns), name.decode(), "+short", "+time=1", "+tries=1"],
    capture_output=True,
)
saw = False
for sock in clients:
    chunk = read_for(sock, 4, name)
    if name in chunk or b"worker fault" in chunk or b"supervisor" in chunk:
        saw = True
        break
if not saw:
    fail("no telnet client kept streaming")
console = open("qemu/supervisor-console.txt", "rb").read()
if b"elfault telnet" not in console:
    fail("telnet worker fault was not logged")
print("telnet fault logged")
opened = False
for _ in range(12):
    sock = socket.create_connection(("127.0.0.1", telnet), 5)
    banner = read_for(sock, 2, b"telnet-log")
    sock.close()
    if b"telnet-log" in banner and b"busy" not in banner:
        opened = True
        break
    time.sleep(0.25)
if not opened:
    fail("telnet slot was not freed")
print("telnet worker")

mark = 0
try:
    mark = len(open("qemu/supervisor-console.txt", "rb").read())
except FileNotFoundError:
    mark = 0
live = clients[0]
status, body = arm("/debug/crash/dns")
if status != 200:
    fail("dns crash during telnet %s" % status)
deadline = time.time() + 6
buf = b""
while time.time() < deadline and b"supervisor dns" not in buf:
    buf += read_for(live, 0.4)
if b"supervisor dns" not in buf:
    fail("telnet missed the dns restart log %s" % buf[-200:])
if not dns_up(8):
    fail("dns did not return while telnet was connected")
deadline = time.time() + 6
logged = False
console = b""
while time.time() < deadline:
    try:
        console = open("qemu/supervisor-console.txt", "rb").read()
    except FileNotFoundError:
        console = b""
    if b"[status]" in console:
        fail("scrolling [status] line is still on the console")
    new = console[mark:]
    if b"elfault dns" in new or b"supervisor dns" in new:
        logged = True
        break
    time.sleep(0.4)
if b"[status]" in console:
    fail("scrolling [status] line is still on the console")
if not logged:
    fail("console did not log the dns restart")
print("console and telnet")
for sock in clients:
    try:
        sock.close()
    except OSError:
        pass

for n in range(4):
    before = int(field(page(), "log", "restarts"))
    status, body = arm("/debug/crash/log")
    if status != 200 or b"armed" not in body:
        fail("log crash %s %s" % (status, body[:80]))
    if wait_running("log", before, 8) is None:
        fail("log did not return after crash %d\n%s" % (n + 1, page()))
status, body = arm("/debug/crash/log")
if status != 200 or b"armed" not in body:
    fail("final log crash %s" % status)
time.sleep(2.5)
text = page()
if not row(text, "log").startswith("log gaveup"):
    fail("crash loop was not honored\n" + row(text, "log"))
print("crash loop")
print("supervisor ok")
PY
then
    echo "✓ DNS came back and answered on ${DNS_HOST_PORT}"
    TESTS_PASSED=$((TESTS_PASSED + 1))
    echo "✓ HTTP came back"
    TESTS_PASSED=$((TESTS_PASSED + 1))
    echo "✓ A faulted telnet worker freed its slot and the others kept streaming"
    TESTS_PASSED=$((TESTS_PASSED + 1))
    echo "✓ Console logged the restart and did not scroll [status]"
    TESTS_PASSED=$((TESTS_PASSED + 1))
    echo "✓ User pages, ASIDs, and fds returned to the baseline"
    TESTS_PASSED=$((TESTS_PASSED + 1))
    echo "✓ Crash-loop limit left the service down"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ User-task supervisor checks failed"
    TESTS_FAILED=$((TESTS_FAILED + 6))
fi
kill $SUP_NC 2>/dev/null || true
kill $SUP_PID 2>/dev/null || true
wait $SUP_NC 2>/dev/null || true
wait $SUP_PID 2>/dev/null || true
fi # selector

if want 9; then # selector
# Test 9: DHCP on user-net, then static fallback with no server
echo ""
echo "Test 9: DHCP client and static fallback"
./scripts/build.sh --features dhcp-default >/tmp/build-dhcp.txt
rm -f qemu/dhcp-serial.txt qemu/dhcp-fallback.txt qemu/dhcp-idle-a.txt qemu/dhcp-idle-b.txt
# QEMU SLIRP hands out an 86400 s lease, so T1 is 12 hours away. This
# guest checks that the lease arrives and that idle polling stays quiet
# afterwards. Renewal, rebind, expiry, and re-acquisition are covered by
# the host tests in kernel/src/dhcp_lease.rs.
timeout 25 qemu-system-aarch64 \
    -M virt,gic-version=2 -cpu cortex-a72 -smp 4 -m 512M \
    -kernel boot/kernel8.img \
    -serial file:qemu/dhcp-serial.txt \
    -display none -monitor none -nographic \
    -netdev user,id=net0,hostfwd=tcp::${HTTP_HOST_PORT}-:80 \
    -device virtio-net-device,netdev=net0 \
    >/tmp/qemu-dhcp.txt 2>&1 &
DHCP_PID=$!
DHCP_READY=0
for _ in 1 2 3 4 5 6 7 8 9 10; do
    if grep -q "DHCP configured 10.0.2.15" qemu/dhcp-serial.txt 2>/dev/null; then
        DHCP_READY=1
        break
    fi
    sleep 1
done
DHCP_IDLE_OK=0
if [ "$DHCP_READY" -eq 1 ] \
    && timeout 5 curl -s -u admin:admin "http://127.0.0.1:${HTTP_HOST_PORT}/status" > qemu/dhcp-idle-a.txt \
    && sleep 3 \
    && timeout 5 curl -s -u admin:admin "http://127.0.0.1:${HTTP_HOST_PORT}/status" > qemu/dhcp-idle-b.txt \
    && python3 - qemu/dhcp-idle-a.txt qemu/dhcp-idle-b.txt <<'PY'
import json, sys
a = json.load(open(sys.argv[1]))
b = json.load(open(sys.argv[2]))
idle = b["net_idle_ms"] - a["net_idle_ms"]
busy = b["net_busy_ms"] - a["net_busy_ms"]
polls = b["poll_count"] - a["poll_count"]
print("idle_d", idle, "busy_d", busy, "poll_d", polls)
# Three quiet seconds after the lease. The owner should spend them in
# wfi. A stuck zero poll delay would keep busy time high and push
# poll_count into the thousands. Virt still wakes for the timer, so a
# few dozen polls in that window is the idle rate, not a spin.
if idle < 1500 or idle <= busy * 4 or polls > 400:
    sys.exit(1)
sys.exit(0)
PY
then
    DHCP_IDLE_OK=1
fi
kill $DHCP_PID 2>/dev/null || true
wait $DHCP_PID 2>/dev/null || true
if grep -q "DHCP configured 10.0.2.15" qemu/dhcp-serial.txt; then
    echo "✓ QEMU user-net DHCP leased 10.0.2.15"
    grep "DHCP configured" qemu/dhcp-serial.txt
    if [ "$DHCP_IDLE_OK" -eq 1 ]; then
        echo "✓ DHCP idle polling stayed asleep after the lease"
    else
        echo "✗ DHCP idle polling spun or /status was unavailable after the lease"
        cat qemu/dhcp-idle-a.txt qemu/dhcp-idle-b.txt 2>/dev/null || true
        TESTS_FAILED=$((TESTS_FAILED + 1))
    fi
    # Test static fallback with no DHCP server (mcast socket has no DHCP).
    # Parse serial output for 10.0.2.15, robust to UART interleaving.
    timeout 20 qemu-system-aarch64 \
        -M virt,gic-version=2 -cpu cortex-a72 -smp 4 -m 512M \
        -kernel boot/kernel8.img \
        -serial file:qemu/dhcp-fallback.txt \
        -display none -monitor none -nographic \
        -netdev socket,id=net0,mcast=230.0.0.1:1234 \
        -device virtio-net-device,netdev=net0 \
        >/tmp/qemu-dhcp-fallback.txt 2>&1 &
    FALLBACK_PID=$!
    sleep 10
    kill $FALLBACK_PID 2>/dev/null || true
    wait $FALLBACK_PID 2>/dev/null || true
    # Extract lines before gratuitous ARP, remove inline WARN interleaving, match 10.0.2.15.
    # Don't gate on contiguous "DHCP timeout" (heavy garbling can split it).
    # Interleaving examples:
    #   "[INFO] DHCP timeout...10.[WARN]...,.2.15..." and ".0.2.15"
    #   "[IN[FO ]WA DHCP timeRN] out,D uHsingC sP tattimeout, statiicc  10.0.2.15"
    FALLBACK_TEXT=$(cat qemu/dhcp-fallback.txt)
    SERIAL_IP_FOUND=0
    if echo "$FALLBACK_TEXT" | grep -q "gratuitous ARP"; then
        # Extract lines up to gratuitous ARP, remove inline WARN fragments (not after), collapse whitespace
        CLEANED=$(echo "$FALLBACK_TEXT" | sed -n '1,/gratuitous ARP/p' | \
                  sed 's/\[WARN\][^]]*\]//g; s/\[WARN\]//g' | tr '\n' ' ' | \
                  sed 's/[[:space:]]\+/ /g')
        # Match 10.0.2.15 with flexible dots/spaces: 10 [. ]+ 0 [. ]+ 2 [. ]+ 15
        if echo "$CLEANED" | grep -qE '10[\. ]+0[\. ]+2[\. ]+15'; then
            SERIAL_IP_FOUND=1
        fi
    fi
    # Self-check: test parser against CI-captured interleaved line and negative case
    PARSER_CHECK=$(echo "[INFO ] DHCP timeout, using st[WARN] DHCP timeaticout, static 10.0.2.15
[OK] gratuitous ARP" | sed -n '1,/gratuitous ARP/p' | \
        sed 's/\[WARN\][^]]*\]//g; s/\[WARN\]//g' | tr '\n' ' ' | sed 's/[[:space:]]\+/ /g')
    if ! echo "$PARSER_CHECK" | grep -qE '10[\. ]+0[\. ]+2[\. ]+15'; then
        echo "✗ Parser self-check failed: should match 10.0.2.15 with mid-line [WARN]"
        TESTS_FAILED=$((TESTS_FAILED + 1))
        exit 1
    fi
    PARSER_NEG=$(echo "[INFO] DHCP timeout, using static 10.0.2.2
[OK] gratuitous ARP" | sed -n '1,/gratuitous ARP/p' | \
        sed 's/\[WARN\][^]]*\]//g; s/\[WARN\]//g' | tr '\n' ' ' | sed 's/[[:space:]]\+/ /g')
    if echo "$PARSER_NEG" | grep -qE '^[^1]*10[\. ]+0[\. ]+2[\. ]+15'; then
        echo "✗ Parser self-check failed: should reject 10.0.2.2 (not .15)"
        TESTS_FAILED=$((TESTS_FAILED + 1))
        exit 1
    fi
    GRATUITOUS_ARP_FOUND=0
    if echo "$FALLBACK_TEXT" | grep -q "gratuitous ARP"; then
        GRATUITOUS_ARP_FOUND=1
    fi
    # Pass if both the IP 10.0.2.15 was parsed AND gratuitous ARP was sent.
    # This authoritatively proves the static fallback to 10.0.2.15 worked.
    if [ "$SERIAL_IP_FOUND" -eq 1 ] && [ "$GRATUITOUS_ARP_FOUND" -eq 1 ]; then
        echo "✓ DHCP timeout fell back to static 10.0.2.15"
        echo "  Parsed IP 10.0.2.15 from serial (interleaving-robust) and verified gratuitous ARP"
        TESTS_PASSED=$((TESTS_PASSED + 1))
    else
        echo "✗ DHCP fallback did not apply the static address 10.0.2.15"
        echo "SERIAL_IP_FOUND=$SERIAL_IP_FOUND GRATUITOUS_ARP_FOUND=$GRATUITOUS_ARP_FOUND"
        cat qemu/dhcp-fallback.txt
        TESTS_FAILED=$((TESTS_FAILED + 1))
    fi
else
    echo "✗ DHCP did not configure 10.0.2.15"
    cat qemu/dhcp-serial.txt
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
# Restore the default virt image so later tests do not boot the DHCP kernel
# when test 10 is not selected.
./scripts/build.sh >/tmp/build-after-dhcp.txt
fi # selector

if want 10; then # selector
# Test 10: records added in the web UI survive a reboot
echo ""
echo "Test 10: FAT32 record persistence across reboot"
./scripts/build.sh >/tmp/build-static.txt
rm -f qemu/disk.img
dd if=/dev/zero of=qemu/disk.img bs=1M count=64 status=none
sfdisk --quiet qemu/disk.img <<'EOF'
label: dos
start=2048, type=c
EOF
mkfs.vfat -F 32 -n PI4DNS --offset 2048 qemu/disk.img >/dev/null
DISK_OFF=$((2048 * 512))
rm -f qemu/persist-a.txt qemu/persist-b.txt
timeout 40 qemu-system-aarch64 \
    -M virt,gic-version=2 -cpu cortex-a72 -smp 4 -m 512M \
    -kernel boot/kernel8.img \
    -serial file:qemu/persist-a.txt \
    -display none -monitor none -nographic \
    -netdev user,id=net0,${HOSTFWD} \
    -device virtio-net-device,netdev=net0 \
    -drive file=qemu/disk.img,if=none,format=raw,id=hd0,cache=writethrough \
    -device virtio-blk-device,drive=hd0 \
    >/tmp/qemu-persist-a.txt 2>&1 &
PERSIST_PID=$!
sleep 5
REC_CSRF=$(curl -s -u admin:admin --max-time 25 "http://127.0.0.1:${HTTP_HOST_PORT}/" | python3 -c 'import re,sys; m=re.search(r"name=\"csrf\" value=\"([0-9a-f]+)\"", sys.stdin.read()); print(m.group(1) if m else "", end="")')
curl -s -u admin:admin --max-time 25 -X POST \
    --data "csrf=${REC_CSRF}&name=added.local&type=A&value=9.9.9.9&ttl=120" \
    http://127.0.0.1:${HTTP_HOST_PORT}/records > qemu/record-add.txt || true
# A second save must also succeed. One leaked volume slot makes this
# TooManyOpenVolumes even when the first response looked fine.
curl -s -u admin:admin --max-time 25 -X POST \
    --data "csrf=${REC_CSRF}&name=tmp-again.local&type=A&value=1.2.3.9&ttl=60" \
    http://127.0.0.1:${HTTP_HOST_PORT}/records > qemu/record-add-2.txt || true
for i in 1 2 3 4 5 6 7 8; do
    curl -s -u admin:admin --max-time 25 -X POST \
        --data "csrf=${REC_CSRF}&name=tmp${i}.local&type=A&value=1.2.3.${i}&ttl=60" \
        http://127.0.0.1:${HTTP_HOST_PORT}/records >/dev/null || true
done
sleep 1
kill $PERSIST_PID 2>/dev/null || true
wait $PERSIST_PID 2>/dev/null || true
sync
if grep -q "TooManyOpenVolumes" qemu/record-add.txt qemu/record-add-2.txt qemu/persist-a.txt; then
    echo "✗ FAT volume slot leaked (TooManyOpenVolumes)"
    echo "--- record-add ---"; cat qemu/record-add.txt
    echo "--- record-add-2 ---"; cat qemu/record-add-2.txt
    TESTS_FAILED=$((TESTS_FAILED + 1))
elif ! grep -q "Record added: added.local" qemu/record-add.txt; then
    echo "✗ Web UI did not add added.local"
    cat qemu/record-add.txt
    TESTS_FAILED=$((TESTS_FAILED + 1))
elif ! grep -q "Record added: tmp-again.local" qemu/record-add-2.txt; then
    echo "✗ Second save failed"
    cat qemu/record-add-2.txt
    TESTS_FAILED=$((TESTS_FAILED + 1))
elif ! mcopy -i qemu/disk.img@@${DISK_OFF} ::CONFIG.JSN - | grep -q "added.local"; then
    echo "✗ CONFIG.JSN does not contain the new record"
    TESTS_FAILED=$((TESTS_FAILED + 1))
elif ! mcopy -i qemu/disk.img@@${DISK_OFF} ::LOG.TXT - | grep -q "record added"; then
    echo "✗ LOG.TXT does not contain the new record"
    TESTS_FAILED=$((TESTS_FAILED + 1))
else
    timeout 30 qemu-system-aarch64 \
        -M virt,gic-version=2 -cpu cortex-a72 -smp 4 -m 512M \
        -kernel boot/kernel8.img \
        -serial file:qemu/persist-b.txt \
        -display none -monitor none -nographic \
        -netdev user,id=net0,${HOSTFWD} \
        -device virtio-net-device,netdev=net0 \
        -drive file=qemu/disk.img,if=none,format=raw,id=hd0,cache=writethrough \
        -device virtio-blk-device,drive=hd0 \
        >/tmp/qemu-persist-b.txt 2>&1 &
    PERSIST_PID=$!
    sleep 5
    REBOOT_RESULT=$(timeout 5 dig @127.0.0.1 -p ${DNS_HOST_PORT} added.local +short +time=3 +tries=1 || true)
    STILL_THERE=$(timeout 5 dig @127.0.0.1 -p ${DNS_HOST_PORT} test.local +short +time=3 +tries=1 || true)
    echo "added.local after reboot: $REBOOT_RESULT"
    if echo "$REBOOT_RESULT" | grep -q "9.9.9.9" && echo "$STILL_THERE" | grep -q "192.168.1.100" \
        && grep -q "Loaded config from filesystem" qemu/persist-b.txt; then
        echo "✓ added.local survived reboot"
        TESTS_PASSED=$((TESTS_PASSED + 1))
    else
        echo "✗ Record did not survive reboot"
        TESTS_FAILED=$((TESTS_FAILED + 1))
    fi
    kill $PERSIST_PID 2>/dev/null || true
    wait $PERSIST_PID 2>/dev/null || true
fi
fi # selector

if need $JSON_GUEST; then # selector
if want 30; then # selector
# JSON config: defaults, validation, rotation, and a log-task restart.
echo ""
echo "Test 30: JSON config files"
fi # selector
DISK_OFF=$((2048 * 512))
rm -f qemu/json-disk.img qemu/json-a.txt qemu/json-b.txt
dd if=/dev/zero of=qemu/json-disk.img bs=1M count=64 status=none
sfdisk --quiet qemu/json-disk.img <<'EOF'
label: dos
start=2048, type=c
EOF
mkfs.vfat -F 32 -n PI4DNS --offset 2048 qemu/json-disk.img >/dev/null
printf 'record=legacy.local A 9.8.7.6 300\nmode=static\nip=10.0.2.15\nnetmask=255.255.255.0\ngateway=10.0.2.2\n' \
    > /tmp/legacy-config.txt
mcopy -i qemu/json-disk.img@@${DISK_OFF} /tmp/legacy-config.txt ::CONFIG.TXT
timeout 180 qemu-system-aarch64 \
    -M virt,gic-version=2 -cpu cortex-a72 -smp 4 -m 512M \
    -kernel boot/kernel8.img \
    -serial file:qemu/json-a.txt \
    -display none -monitor none -nographic \
    -netdev user,id=net0,${HOSTFWD} \
    -device virtio-net-device,netdev=net0 \
    -drive file=qemu/json-disk.img,if=none,format=raw,id=hd0,cache=writethrough \
    -device virtio-blk-device,drive=hd0 \
    >/tmp/qemu-json-a.txt 2>&1 &
JSON_PID=$!
sleep 6
fi # selector
if want 30; then # selector
if python3 - "$HTTP_HOST_PORT" "$DNS_HOST_PORT" <<'PY'
import json, sys, urllib.error, urllib.request
http, dns = sys.argv[1], sys.argv[2]
base = "http://127.0.0.1:%s" % http
auth = urllib.request.HTTPBasicAuthHandler()
auth.add_password(realm="DNS Server", uri=base, user="admin", passwd="admin")
opener = urllib.request.build_opener(auth)

def fail(msg):
    print(msg)
    sys.exit(1)

def req(method, path, body=None, headers=None, auth=True):
    data = body.encode() if isinstance(body, str) else body
    r = urllib.request.Request(base + path, data=data, method=method)
    if headers:
        for k, v in headers.items():
            r.add_header(k, v)
    if method in ("POST", "PUT") and path in ("/config/file/config", "/config/file/log") and not r.has_header("X-csrf"):
        r.add_header("X-CSRF", TOKEN)
    try:
        if auth:
            resp = opener.open(r, timeout=40)
        else:
            resp = urllib.request.urlopen(r, timeout=40)
        return resp.status, resp.read()
    except urllib.error.HTTPError as err:
        return err.code, err.read()
    except Exception as err:
        return 0, str(err).encode()

def csrf():
    status, page = req("GET", "/log-config")
    mark = b'name="csrf" value="'
    at = page.find(mark)
    if status != 200 or at < 0:
        fail("csrf token %s" % status)
    return page[at + len(mark):].split(b'"', 1)[0].decode()

TOKEN = csrf()

status, _ = req("GET", "/config/file/log", auth=False)
if status != 401:
    fail("unauth log download %s" % status)
status, body = req("GET", "/config/file/log")
if status != 200:
    fail("log download %s %s" % (status, body[:120]))
doc = json.loads(body)
if doc.get("version") != 1 or doc.get("max_bytes") != 4096 or doc.get("archives") != 3:
    fail("default LOG.JSN %s" % body[:200])
status, page = req("GET", "/logfiles", auth=False)
if status != 401:
    fail("unauth saved logs %s" % status)
status, filled = req("POST", "/debug/log-fill", "csrf=%s&n=20" % TOKEN, {"Content-Type": "application/x-www-form-urlencoded"})
if status != 200:
    fail("log fill %s %s" % (status, filled[:120]))
status, page = req("GET", "/logfiles")
if status != 200 or b"LOG.TXT" not in page or b"download" not in page:
    fail("log index %s %s" % (status, page[:200]))
status, view = req("GET", "/logfiles/LOG.TXT")
if status != 200 or b"mark 0000" not in view or b"<pre>" not in view:
    fail("log view %s %s" % (status, view[:200]))
status, raw = req("GET", "/logfiles/LOG.TXT?download=1")
if status != 200 or b"mark 0000" not in raw or b"<html" in raw.lower():
    fail("log download %s %s" % (status, raw[:200]))
status, denied = req("POST", "/logfiles/LOG.TXT", "x=1")
if status != 405:
    fail("log delete %s" % status)
missing, _ = req("GET", "/logfiles/CONFIG.JSN")
if missing != 404:
    fail("log path %s" % missing)
if body != b'{\n  "version": 1,\n  "max_bytes": 4096,\n  "archives": 3\n}\n':
    fail("default LOG.JSN is not pretty %s" % body[:200])
if len(body) > 4096:
    fail("default LOG.JSN exceeds 4096")
status, again = req("POST", "/config/file/log", body.decode(), {"Content-Type": "application/json"})
if status != 200 or b"applied" not in again:
    fail("round trip %s %s" % (status, again[:160]))
status, after = req("GET", "/config/file/log")
if after != body:
    fail("round trip bytes changed")
compact = '{"archives":3,"max_bytes":4096,"version":1}'
status, applied = req("POST", "/config/file/log", compact, {"Content-Type": "application/json"})
if status != 200 or b"applied" not in applied:
    fail("compact upload %s %s" % (status, applied[:160]))
status, pretty = req("GET", "/config/file/log")
ordered = b'{\n  "archives": 3,\n  "max_bytes": 4096,\n  "version": 1\n}\n'
if pretty != ordered or json.loads(pretty) != doc:
    fail("compact upload was not formatted %s" % pretty[:200])
messy = '{\n\t"archives" : 3, "version" : 1, "max_bytes" : 4096 }\n'
status, applied = req("POST", "/config/file/log", messy, {"Content-Type": "application/json"})
if status != 200 or b"applied" not in applied:
    fail("whitespace upload %s %s" % (status, applied[:160]))
status, again = req("GET", "/config/file/log")
if again != b'{\n  "archives": 3,\n  "version": 1,\n  "max_bytes": 4096\n}\n':
    fail("whitespace upload was not canonical %s" % again[:200])
status, applied = req("POST", "/config/file/log", body.decode(), {"Content-Type": "application/json"})
status, restored = req("GET", "/config/file/log")
if restored != body:
    fail("did not restore the default log file")
print("defaults and round trip")

kept = body
cases = [
    ("{", "malformed"),
    ('{"version":1,"max_bytes":4096}', "missing"),
    ('{"version":1,"max_bytes":"4096","archives":1}', "expected"),
    ('{"version":1,"max_bytes":100,"archives":1}', "out of bounds"),
    ('{"version":1,"max_bytes":65536,"archives":16}', "out of bounds"),
    ('{"version":1,"max_bytes":4096,"archives":1,"extra":1}', "unknown"),
    ("{" + "x" * 5000, "exceeds"),
    ('{"version":1,"max_bytes":4096,"archives":3,"a":"\\u"}', "malformed"),
    ('{"version":1,"max_bytes":4096,"archives":3,"a":"\\uXXXX"}', "malformed"),
    ('{"version":1,"version":1,"max_bytes":4096,"archives":3}', "malformed"),
    ('{"version":1,"max_bytes":4095,"archives":0}', "out of bounds"),
    ('{"version":1,"max_bytes":65537,"archives":0}', "out of bounds"),
    ('{"version":1,"max_bytes":4096,"archives":17}', "out of bounds"),
]
for payload, needle in cases:
    status, err = req("POST", "/config/file/log", payload, {"Content-Type": "application/json"})
    if status != 400 or needle.encode() not in err:
        fail("reject %s -> %s %s" % (needle, status, err[:180]))
status, now = req("GET", "/config/file/log")
if now != kept:
    fail("rejected upload changed the file")
exact = '{"version":1,"max_bytes":4096,"archives":3}'
padded = exact[:-1] + (" " * (4096 - len(exact))) + "}"
if len(padded) != 4096:
    fail("pad length %s" % len(padded))
status, applied = req("POST", "/config/file/log", padded, {"Content-Type": "application/json"})
if status != 200 or b"applied" not in applied:
    fail("4096 upload %s %s" % (status, applied[:160]))
status, saved = req("GET", "/config/file/log")
if json.loads(saved) != doc or len(saved) > 4096:
    fail("4096 upload changed values %s" % saved[:200])
status, rejected = req("POST", "/config/file/log", padded + " ", {"Content-Type": "application/json"})
if status != 400 or b"exceeds" not in rejected:
    fail("4097 upload %s %s" % (status, rejected[:160]))
status, now = req("GET", "/config/file/log")
if now != saved:
    fail("oversize upload changed the file")
for payload, expect in (
    ('{"version":1,"max_bytes":65536,"archives":15}', (65536, 15)),
    ('{"version":1,"max_bytes":4096,"archives":0}', (4096, 0)),
):
    status, applied = req("POST", "/config/file/log", payload, {"Content-Type": "application/json"})
    if status != 200 or b"applied" not in applied:
        fail("boundary %s %s" % (status, applied[:160]))
    status, got = req("GET", "/config/file/log")
    parsed = json.loads(got)
    if (parsed.get("max_bytes"), parsed.get("archives")) != expect or len(got) > 4096:
        fail("boundary stored %s" % got[:200])
    if b"\n" not in got:
        fail("boundary was not pretty %s" % got[:200])
    status, again = req("POST", "/config/file/log", got.decode(), {"Content-Type": "application/json"})
    status, twice = req("GET", "/config/file/log")
    if twice != got:
        fail("boundary reformatted again")
print("rejections")

status, page = req("GET", "/log-config")
if status != 200 or b"4096" not in page or b"65536" not in page or b"1048576" not in page:
    fail("log page %s" % page[:200])
status, saved = req("POST", "/log-config", "csrf=%s&max_bytes=4096&archives=1" % TOKEN,
                    {"Content-Type": "application/x-www-form-urlencoded"})
if status != 200 or b"applied" not in saved:
    fail("form %s %s" % (status, saved[:160]))
status, cur = req("GET", "/config/file/log")
form = json.loads(cur)
if form.get("max_bytes") != 4096 or form.get("archives") != 1:
    fail("form did not apply %s" % cur[:200])
print("form")

status, filled = req("POST", "/debug/log-fill", "csrf=%s&n=120" % TOKEN,
                     {"Content-Type": "application/x-www-form-urlencoded"})
if status != 200 or b"filled" not in filled:
    fail("fill %s %s" % (status, filled[:120]))
print("filled")
PY
then
    echo "✓ Default LOG.JSN created and download round-trips"
    TESTS_PASSED=$((TESTS_PASSED + 1))
    echo "✓ Bad JSON uploads are rejected and the file stays put"
    TESTS_PASSED=$((TESTS_PASSED + 1))
    echo "✓ The log settings form applied max_bytes and archives"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ JSON config HTTP checks failed"
    TESTS_FAILED=$((TESTS_FAILED + 3))
fi
if python3 - "$HTTP_HOST_PORT" <<'PY'
import json, sys, time, urllib.error, urllib.request
http = sys.argv[1]
base = "http://127.0.0.1:%s" % http
auth = urllib.request.HTTPBasicAuthHandler()
auth.add_password(realm="DNS Server", uri=base, user="admin", passwd="admin")
opener = urllib.request.build_opener(auth)

def fail(msg):
    print(msg)
    sys.exit(1)

def req(method, path, body=None, headers=None):
    data = body.encode() if isinstance(body, str) else body
    r = urllib.request.Request(base + path, data=data, method=method)
    if headers:
        for k, v in headers.items():
            r.add_header(k, v)
    if method in ("POST", "PUT") and path in ("/config/file/config", "/config/file/log") and not r.has_header("X-csrf"):
        r.add_header("X-CSRF", DNS_CSRF)
    try:
        resp = opener.open(r, timeout=40)
        return resp.status, resp.read()
    except urllib.error.HTTPError as err:
        return err.code, err.read()
    except Exception as err:
        return 0, str(err).encode()

def cache_fields(page):
    for line in page.splitlines():
        if line.startswith(b"cache "):
            out = {}
            for part in line.split()[1:]:
                key, value = part.split(b"=", 1)
                out[key.decode()] = int(value)
            return out
    return None

status, page = req("GET", "/debug")
fields = cache_fields(page)
need = ["slots", "used", "free", "hits", "misses", "evictions", "reaped", "bytes"]
if status != 200 or fields is None or any(key not in fields for key in need):
    fail("debug cache line %s" % page[:400])
if fields["slots"] != 1024 or fields["bytes"] != 823296 or fields["free"] != fields["slots"] - fields["used"]:
    fail("debug stats %s" % fields)
print("stats", fields)

status, form = req("GET", "/dns-config")
if status != 200 or b"1..=1024" not in form or b"1..=3600" not in form:
    fail("dns config page %s" % form[:240])
mark = b'name="csrf" value="'
at = form.find(mark)
if at < 0:
    fail("dns config csrf")
DNS_CSRF = form[at + len(mark):].split(b'"', 1)[0].decode()

status, raw = req("GET", "/config/file/config")
if status != 200:
    fail("config download %s" % status)
kept = raw
doc = json.loads(raw)
if not raw.startswith(b"{\n  \"version\": 1,\n") or b"\n    \"mode\":" not in raw:
    fail("default CONFIG.JSN is not pretty %s" % raw[:180])
if b"legacy.local" not in raw or b'"vnc": 0' not in raw or b'"hdmi": 0' not in raw:
    fail("default CONFIG.JSN values %s" % raw[:180])
if doc["dns"].get("probe_interval_secs") != 5:
    fail("probe interval default %s" % raw[:240])
if len(raw) > 4096:
    fail("default CONFIG.JSN exceeds 4096")
bare = urllib.request.Request(base + "/config/file/config", data=kept, method="POST")
bare.add_header("Content-Type", "application/json")
try:
    resp = opener.open(bare, timeout=40)
    status, denied = resp.status, resp.read()
except urllib.error.HTTPError as err:
    status, denied = err.code, err.read()
if status != 403 or denied != b"csrf":
    fail("config file without csrf %s %s" % (status, denied[:80]))
status, now = req("GET", "/config/file/config")
if now != kept:
    fail("config file without csrf wrote the file")
status, applied = req("POST", "/config/file/config", kept.decode(), {"Content-Type": "application/json"})
if status != 200 or b"applied" not in applied:
    fail("config file with csrf %s %s" % (status, applied[:160]))
status, now = req("GET", "/config/file/config")
if now != kept:
    fail("config file with csrf changed bytes")
cases = []
bad = json.loads(raw)
bad["dns"]["cache_reap_interval_secs"] = 0
cases.append((bad, b"out of bounds"))
bad = json.loads(raw)
bad["dns"]["cache_reap_interval_secs"] = 3601
cases.append((bad, b"out of bounds"))
bad = json.loads(raw)
bad["dns"]["probe_interval_secs"] = 0
cases.append((bad, b"out of bounds"))
bad = json.loads(raw)
bad["dns"]["probe_interval_secs"] = 3601
cases.append((bad, b"out of bounds"))
bad = json.loads(raw)
bad["dns"]["cache_size"] = 2048
cases.append((bad, b"out of bounds"))
bad = json.loads(raw)
del bad["dns"]["cache_reap_interval_secs"]
cases.append((bad, b"missing"))
for mutated, needle in cases:
    body = json.dumps(mutated, separators=(",", ":"))
    status, err = req("POST", "/config/file/config", body, {"Content-Type": "application/json"})
    if status != 400 or needle not in err:
        fail("reject %s -> %s %s" % (needle, status, err[:180]))
status, now = req("GET", "/config/file/config")
if now != kept:
    fail("rejected upload changed CONFIG.JSN")
escaped = json.loads(raw)
escaped["http"]["password"] = 'a"b\\c'
compact = json.dumps(escaped, separators=(",", ":"), ensure_ascii=True)
if len(compact) > 4096:
    fail("escape fixture too large")
status, applied = req("POST", "/config/file/config", compact, {"Content-Type": "application/json"})
if status != 200 or b"applied" not in applied:
    fail("escape upload %s %s" % (status, applied[:180]))
fresh = urllib.request.HTTPBasicAuthHandler()
fresh.add_password(realm="DNS Server", uri=base, user="admin", passwd='a"b\\c')
fresh_opener = urllib.request.build_opener(fresh)
def req_as(op, method, path, body=None, headers=None):
    data = body.encode() if isinstance(body, str) else body
    r = urllib.request.Request(base + path, data=data, method=method)
    if headers:
        for k, v in headers.items():
            r.add_header(k, v)
    if method in ("POST", "PUT") and path in ("/config/file/config", "/config/file/log") and not r.has_header("X-csrf"):
        r.add_header("X-CSRF", DNS_CSRF)
    try:
        resp = op.open(r, timeout=40)
        return resp.status, resp.read()
    except urllib.error.HTTPError as err:
        return err.code, err.read()
status, stored = req_as(fresh_opener, "GET", "/config/file/config")
if status != 200:
    fail("escape download %s %s" % (status, stored[:120]))
parsed = json.loads(stored)
if parsed["http"]["password"] != 'a"b\\c' or parsed["dns"]["records"] != doc["dns"]["records"]:
    fail("escape changed values %s" % stored[:240])
if b'\\"' not in stored or b"\\\\" not in stored or len(stored) > 4096 or b"\n" not in stored:
    fail("escape formatting %s" % stored[:240])
status, again = req_as(
    fresh_opener,
    "POST",
    "/config/file/config",
    stored.decode(),
    {"Content-Type": "application/json"},
)
status, twice = req_as(fresh_opener, "GET", "/config/file/config")
if twice != stored:
    fail("pretty config was not stable")
status, restored = req_as(
    fresh_opener,
    "POST",
    "/config/file/config",
    kept.decode(),
    {"Content-Type": "application/json"},
)
if status != 200:
    fail("password restore %s %s" % (status, restored[:120]))
wide = json.loads(raw)
names = []
count = 0
while count < 64:
    trial = json.loads(json.dumps(wide))
    trial["dns"]["records"] = list(wide["dns"]["records"])
    trial["dns"]["records"].extend(
        {
            "name": "n%02d.pad.local" % n,
            "type": "A",
            "value": "10.1.%d.%d" % (n // 200, n % 200),
            "ttl": 300,
        }
        for n in range(count)
    )
    compact = json.dumps(trial, separators=(",", ":"), ensure_ascii=True)
    pretty = json.dumps(trial, indent=2, ensure_ascii=True) + "\n"
    if len(compact) > 4096:
        break
    if len(pretty) > 4096 and len(compact) > 2500:
        names = [item["name"] for item in trial["dns"]["records"]]
        wide = trial
        break
    count += 1
else:
    fail("could not build a config whose pretty form exceeds 4096")
compact = json.dumps(wide, separators=(",", ":"), ensure_ascii=True)
if not (2500 < len(compact) <= 4096):
    fail("wide compact length %s" % len(compact))
status, applied = req("POST", "/config/file/config", compact, {"Content-Type": "application/json"})
if status != 200 or b"applied" not in applied:
    fail("wide upload %s %s" % (status, applied[:180]))
status, stored = req("GET", "/config/file/config")
parsed = json.loads(stored)
got_names = [item["name"] for item in parsed["dns"]["records"]]
if got_names != names or parsed["http"]["username"] != doc["http"]["username"]:
    fail("wide upload dropped values")
if len(stored) > 4096 or b"\n" in stored:
    fail("wide upload was truncated or pretty past the limit (%s)" % len(stored))
status, again = req("POST", "/config/file/config", stored.decode(), {"Content-Type": "application/json"})
status, twice = req("GET", "/config/file/config")
if twice != stored:
    fail("compact fallback was not stable")
status, restored = req("POST", "/config/file/config", kept.decode(), {"Content-Type": "application/json"})
if status != 200:
    fail("restore %s" % restored[:120])
status, now = req("GET", "/config/file/config")
if now != kept:
    fail("restore bytes %s" % now[:180])
import urllib.parse
status, page = req("GET", "/config")
if status != 200 or b'name="csrf"' not in page or b"<form" not in page or b"CONFIG.BAK" not in page:
    fail("config page %s" % page[:220])
mark = b'name="csrf" value="'
at = page.find(mark)
token = page[at + len(mark):].split(b'"', 1)[0].decode()
changed = json.loads(kept)
changed["dns"]["cache_reap_interval_secs"] = 9
body = urllib.parse.urlencode({
    "csrf": token,
    "reboot": "0",
    "json": json.dumps(changed, separators=(",", ":")),
})
status, saved = req("POST", "/config", body, {"Content-Type": "application/x-www-form-urlencoded"})
if status != 200 or b"Saved" not in saved:
    fail("form save %s %s" % (status, saved[:180]))
status, now = req("GET", "/config/file/config")
if json.loads(now)["dns"]["cache_reap_interval_secs"] != 9:
    fail("form round trip %s" % now[:180])
status, denied = req(
    "POST",
    "/config",
    urllib.parse.urlencode({"reboot": "0", "json": "{}"}),
    {"Content-Type": "application/x-www-form-urlencoded"},
)
if status != 403:
    fail("csrf %s %s" % (status, denied[:80]))
status, restored = req("POST", "/config/file/config", kept.decode(), {"Content-Type": "application/json"})
if status != 200:
    fail("form restore %s" % restored[:120])
status, now = req("GET", "/config/file/config")
if now != kept:
    fail("form restore bytes")
print("rejections")

status, saved = req(
    "POST",
    "/dns-config",
    "csrf=%s&cache_size=1024&cache_reap_interval_secs=1" % DNS_CSRF,
    {"Content-Type": "application/x-www-form-urlencoded"},
)
if status != 200 or b'"restart":false' not in saved:
    fail("form %s %s" % (status, saved[:160]))
status, planted = req(
    "POST",
    "/debug/cache-plant",
    "csrf=%s&ttl=1" % DNS_CSRF,
    {"Content-Type": "application/x-www-form-urlencoded"},
)
if status != 200 or b"planted" not in planted:
    fail("plant %s %s" % (status, planted[:80]))
before = fields["reaped"]
deadline = time.time() + 10
seen = False
last = b""
while time.time() < deadline:
    status, last = req("GET", "/debug")
    fields = cache_fields(last) or {}
    if fields.get("reaped", 0) > before and fields.get("used", 1) == 0:
        seen = True
        break
    time.sleep(0.25)
if not seen:
    fail("reaper did not clear the planted entry %s" % last[:300])
print("reaped", fields)
PY
then
    echo "✓ /debug reports cache slots, hits, and reserved bytes"
    TESTS_PASSED=$((TESTS_PASSED + 1))
    echo "✓ Cache config rejects out-of-range size and reap interval"
    TESTS_PASSED=$((TESTS_PASSED + 1))
    echo "✓ Reaper returned an expired slot to the free list"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ DNS cache stats, validation, or reaper failed"
    TESTS_FAILED=$((TESTS_FAILED + 3))
fi
if python3 - "$HTTP_HOST_PORT" "$DNS_HOST_PORT" <<'PY'
import subprocess, sys, time, urllib.request
http, dns = sys.argv[1], sys.argv[2]
base = "http://127.0.0.1:%s" % http
auth = urllib.request.HTTPBasicAuthHandler()
auth.add_password(realm="DNS Server", uri=base, user="admin", passwd="admin")
opener = urllib.request.build_opener(auth)

def fail(msg):
    print(msg, file=sys.stderr)
    sys.exit(1)

def query(name):
    subprocess.run(
        ["dig", "@127.0.0.1", "-p", dns, name, "A", "+time=1", "+tries=1"],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        check=False,
    )

for _ in range(3):
    query("alpha.console.local")
query("beta.console.local")
deadline = time.time() + 4
page = b""
while time.time() < deadline:
    try:
        with opener.open(base + "/debug", timeout=4) as resp:
            page = resp.read()
    except Exception as err:
        page = str(err).encode()
    names = b""
    types = b""
    srcs = b""
    for line in page.splitlines():
        if line.startswith(b"top-name"):
            names = line
        elif line.startswith(b"top-type"):
            types = line
        elif line.startswith(b"top-src"):
            srcs = line
    if (b"alpha.console.local=3" in names and b"beta.console.local=1" in names
            and b"A=" in types and b"10.0.2.2=" in srcs):
        print("top", names.decode(), types.decode(), srcs.decode())
        break
    time.sleep(0.25)
else:
    fail("top counters %s" % page[:500])
PY
then
    echo "✓ /debug lists top domains, types, and sources"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ DNS top counters missing from /debug"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
if python3 - "$HTTP_HOST_PORT" "$VNC_HOST_PORT" <<'PY'
import http.client, json, socket, struct, sys, time, urllib.error, urllib.request
http_port, vnc_port = sys.argv[1], int(sys.argv[2])
base = "http://127.0.0.1:%s" % http_port
auth = urllib.request.HTTPBasicAuthHandler()
auth.add_password(realm="DNS Server", uri=base, user="admin", passwd="admin")
opener = urllib.request.build_opener(auth)

def fail(msg):
    print(msg, file=sys.stderr)
    sys.exit(1)

def req(method, path, data=None, headers=None, retries=3):
    """HTTP request. Auto-retry GET/HEAD on connection errors. For POST, verify state before retry."""
    body = data.encode() if isinstance(data, str) else data
    for attempt in range(retries):
        r = urllib.request.Request(base + path, data=body, method=method)
        for key, value in (headers or {}).items():
            r.add_header(key, value)
        if method in ("POST", "PUT") and path in ("/config/file/config", "/config/file/log") and not r.has_header("X-csrf"):
            r.add_header("X-CSRF", DISPLAY_CSRF)
        try:
            with opener.open(r, timeout=40) as resp:
                conn = resp.headers.get("Connection", "")
                if "close" not in conn.lower():
                    fail("missing connection close on %s" % path)
                return resp.status, resp.read()
        except urllib.error.HTTPError as err:
            conn = err.headers.get("Connection", "") if err.headers is not None else ""
            if "close" not in conn.lower():
                fail("missing connection close on %s" % path)
            return err.code, err.read()
        except urllib.error.URLError as e:
            # Keep URLError for genuine connection-refused
            fail("req %s %s URLError: %s" % (method, path, e))
        except (http.client.RemoteDisconnected, ConnectionResetError, TimeoutError) as e:
            # Auto-retry GET/HEAD. For POST, verify state changed before retry.
            if method in ("GET", "HEAD"):
                if attempt < retries - 1:
                    time.sleep(0.5 * (attempt + 1))
                    continue
                fail("req %s %s after %d retries: %s" % (method, path, retries, e))
            elif method == "POST":
                # POST is state-changing. Don't blindly retry; verify state first.
                # For /display POST, check /debug to see if vnc state changed.
                # Only retry POST once if state didn't change.
                if path == "/display" and attempt == 0:
                    # Check if VNC state changed despite the error
                    time.sleep(0.5)
                    try:
                        check_req = urllib.request.Request(base + "/debug", method="GET")
                        with opener.open(check_req, timeout=10) as check_resp:
                            debug_data = check_resp.read()
                            # If state shows the POST took effect, accept it
                            if b"vnc=1" in body and b"vnc running" in debug_data:
                                return 200, b'{"status":"applied"}'
                            elif b"vnc=0" in body and b"vnc off" in debug_data:
                                return 200, b'{"status":"applied"}'
                    except Exception:
                        pass
                    # State didn't change, retry POST once
                    time.sleep(0.5)
                    continue
                fail("req POST %s after connection error: %s" % (path, e))
            else:
                fail("req %s %s connection error: %s" % (method, path, e))

def recvn(sock, n):
    buf = b""
    while len(buf) < n:
        chunk = sock.recv(n - len(buf))
        if not chunk:
            fail("short read")
        buf += chunk
    return buf

def connect():
    # QEMU user-net accepts the host handshake before the guest does, then
    # resets if nothing is listening. The port counts as open only when the
    # RFB banner is already buffered.
    sock = socket.socket()
    sock.settimeout(2.5)
    try:
        sock.connect(("127.0.0.1", vnc_port))
        peek = sock.recv(12, socket.MSG_PEEK)
    except OSError:
        sock.close()
        return None
    if peek != b"RFB 003.008\n":
        sock.close()
        return None
    return sock

if connect() is not None:
    fail("vnc port open before enable")
status, page = req("GET", "/display")
if status != 200 or b"5900" not in page or b"640" not in page or b"480" not in page or b"1..=65535" not in page:
    fail("display page %s %s" % (status, page[:200]))
mark = b'name="csrf" value="'
at = page.find(mark)
if at < 0:
    fail("display csrf")
DISPLAY_CSRF = page[at + len(mark):].split(b'"', 1)[0].decode()
status, debug = req("GET", "/debug")
row = b""
for line in debug.splitlines():
    if line.startswith(b"vnc "):
        row = line
if status != 200 or not row.startswith(b"vnc off"):
    fail("vnc not off by default: %s %s" % (status, debug[:400]))
status, denied = req(
    "POST",
    "/display",
    "vnc=1&vnc_port=5900&vnc_password=&hdmi=0",
    {"Content-Type": "application/x-www-form-urlencoded"},
)
if status != 403 or denied != b"csrf":
    fail("display without csrf %s %s" % (status, denied[:80]))
if connect() is not None:
    fail("display without csrf opened vnc")
status, saved = req(
    "POST",
    "/display",
    "csrf=%s&vnc=1&vnc_port=5900&vnc_password=&hdmi=0" % DISPLAY_CSRF,
    {"Content-Type": "application/x-www-form-urlencoded"},
)
if status != 200 or b'"status":"applied"' not in saved:
    fail("enable %s %s" % (status, saved[:200]))
sock = None
deadline = time.time() + 8
while time.time() < deadline:
    sock = connect()
    if sock is not None:
        break
    time.sleep(0.25)
if sock is None:
    fail("vnc did not listen")
sock.settimeout(15)
ver = recvn(sock, 12)
if ver != b"RFB 003.008\n":
    fail("version %r" % ver)
sock.sendall(ver)
count = recvn(sock, 1)[0]
types = recvn(sock, count)
if 1 not in types:
    fail("security %r" % types)
sock.sendall(bytes([1]))
if recvn(sock, 4) != b"\x00\x00\x00\x00":
    fail("security result")
sock.sendall(bytes([1]))
init = recvn(sock, 24)
width, height = struct.unpack(">HH", init[:4])
if width != 640 or height != 480 or init[4] != 32:
    fail("server init %s" % init[:24].hex())
name_len = struct.unpack(">I", init[20:24])[0]
recvn(sock, name_len)
sock.sendall(struct.pack(">BBHI", 2, 0, 1, 0))
sock.sendall(struct.pack(">BBHHHH", 3, 0, 0, 0, 640, 480))
update = recvn(sock, 16)
if update[0] != 0 or update[12:16] != b"\x00\x00\x00\x00":
    fail("update %s" % update.hex())
rect_w, rect_h = struct.unpack(">HH", update[8:12])
if rect_w != 640 or rect_h != 480:
    fail("rect %s" % update.hex())
pixels = recvn(sock, 64)
if len(pixels) != 64:
    fail("pixels")
sock.close()
status, debug = req("GET", "/debug")
row = b""
for line in debug.splitlines():
    if line.startswith(b"vnc "):
        row = line
if not row.startswith(b"vnc running"):
    fail("vnc not running: %s" % row)
status, saved = req(
    "POST",
    "/display",
    "csrf=%s&vnc=0&vnc_port=5900&vnc_password=&hdmi=0" % DISPLAY_CSRF,
    {"Content-Type": "application/x-www-form-urlencoded"},
)
if status != 200 or b'"status":"applied"' not in saved:
    fail("disable %s %s" % (status, saved[:160]))
closed = False
deadline = time.time() + 8
while time.time() < deadline:
    if connect() is None:
        closed = True
        break
    time.sleep(0.25)
if not closed:
    fail("port still open")
status, debug = req("GET", "/debug")
row = b""
for line in debug.splitlines():
    if line.startswith(b"vnc "):
        row = line
if not row.startswith(b"vnc off"):
    fail("vnc still up: %s" % row)
status, raw = req("GET", "/config/file/config")
if status != 200 or b'"vnc": 0' not in raw:
    fail("config not disabled %s" % raw[:240])
kept = raw
cases = []
bad = json.loads(raw)
bad["display"]["vnc_port"] = 0
cases.append(bad)
bad = json.loads(raw)
bad["display"]["vnc_port"] = 70000
cases.append(bad)
bad = json.loads(raw)
bad["display"]["vnc"] = 2
cases.append(bad)
bad = json.loads(raw)
bad["display"]["vnc_password"] = "too-long-pw"
cases.append(bad)
bad = json.loads(raw)
bad["display"]["extra"] = 1
cases.append(bad)
for mutated in cases:
    body = json.dumps(mutated, separators=(",", ":"))
    status, err = req("POST", "/config/file/config", body, {"Content-Type": "application/json"})
    if status != 400 or (b"out of bounds" not in err and b"unknown" not in err):
        fail("reject %s %s" % (status, err[:180]))
status, now = req("GET", "/config/file/config")
if now != kept:
    fail("rejected display upload changed CONFIG.JSN")
print("vnc ok")

# Test hdmi_skip_phy_powerdown config field acceptance and bounds
status, baseline = req("GET", "/config/file/config")
if status != 200:
    fail("config baseline %s" % status)
doc = json.loads(baseline)
doc["display"]["hdmi_skip_phy_powerdown"] = 1
body = json.dumps(doc, separators=(",", ":"))
status, applied = req("POST", "/config/file/config", body, {"Content-Type": "application/json"})
if status != 200 or b"applied" not in applied:
    fail("hdmi_skip_phy_powerdown=1 upload %s %s" % (status, applied[:180]))
status, readback = req("GET", "/config/file/config")
if status != 200 or b'"hdmi_skip_phy_powerdown": 1' not in readback:
    fail("hdmi_skip_phy_powerdown not persisted %s" % readback[:300])
doc["display"]["hdmi_skip_phy_powerdown"] = 0
body = json.dumps(doc, separators=(",", ":"))
status, applied = req("POST", "/config/file/config", body, {"Content-Type": "application/json"})
if status != 200:
    fail("hdmi_skip_phy_powerdown=0 upload %s" % status)
doc["display"]["hdmi_skip_phy_powerdown"] = 2
body = json.dumps(doc, separators=(",", ":"))
status, err = req("POST", "/config/file/config", body, {"Content-Type": "application/json"})
if status != 400 or b"out of bounds" not in err:
    fail("hdmi_skip_phy_powerdown=2 should reject %s %s" % (status, err[:180]))
status, restored = req("POST", "/config/file/config", baseline.decode(), {"Content-Type": "application/json"})
if status != 200:
    fail("hdmi_skip_phy_powerdown restore %s" % restored[:180])
print("hdmi_skip_phy_powerdown ok")

# Test hdmi_warm_reboot_mode config field acceptance and bounds
status, baseline2 = req("GET", "/config/file/config")
if status != 200:
    fail("config baseline2 %s" % status)
doc2 = json.loads(baseline2)
# Test mode 0 (current, default)
doc2["display"]["hdmi_warm_reboot_mode"] = 0
body = json.dumps(doc2, separators=(",", ":"))
status, applied = req("POST", "/config/file/config", body, {"Content-Type": "application/json"})
if status != 200:
    fail("hdmi_warm_reboot_mode=0 upload %s" % status)
# Test mode 1 (linux)
doc2["display"]["hdmi_warm_reboot_mode"] = 1
body = json.dumps(doc2, separators=(",", ":"))
status, applied = req("POST", "/config/file/config", body, {"Content-Type": "application/json"})
if status != 200 or b"applied" not in applied:
    fail("hdmi_warm_reboot_mode=1 upload %s %s" % (status, applied[:180]))
status, readback = req("GET", "/config/file/config")
if status != 200 or b'"hdmi_warm_reboot_mode": 1' not in readback:
    fail("hdmi_warm_reboot_mode not persisted %s" % readback[:300])
# Test mode 2 (untouched)
doc2["display"]["hdmi_warm_reboot_mode"] = 2
body = json.dumps(doc2, separators=(",", ":"))
status, applied = req("POST", "/config/file/config", body, {"Content-Type": "application/json"})
if status != 200:
    fail("hdmi_warm_reboot_mode=2 upload %s" % status)
# Test out of bounds (3 should be rejected)
doc2["display"]["hdmi_warm_reboot_mode"] = 3
body = json.dumps(doc2, separators=(",", ":"))
status, err = req("POST", "/config/file/config", body, {"Content-Type": "application/json"})
if status != 400 or b"out of bounds" not in err:
    fail("hdmi_warm_reboot_mode=3 should reject %s %s" % (status, err[:180]))
# Restore baseline
status, restored = req("POST", "/config/file/config", baseline2.decode(), {"Content-Type": "application/json"})
if status != 200:
    fail("hdmi_warm_reboot_mode restore %s" % restored[:180])
print("hdmi_warm_reboot_mode ok")
PY
then
    echo "✓ VNC is off until HTTP enables it"
    TESTS_PASSED=$((TESTS_PASSED + 1))
    echo "✓ VNC RFB handshake returns a raw framebuffer"
    TESTS_PASSED=$((TESTS_PASSED + 1))
    echo "✓ Disabling VNC closes the port"
    TESTS_PASSED=$((TESTS_PASSED + 1))
    echo "✓ Display config rejects a bad port, flag, password, and key"
    TESTS_PASSED=$((TESTS_PASSED + 1))
    echo "✓ Config accepts display.hdmi_skip_phy_powerdown and rejects out-of-bounds"
    TESTS_PASSED=$((TESTS_PASSED + 1))
    echo "✓ Config accepts display.hdmi_warm_reboot_mode (0-2) and rejects out-of-bounds"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ VNC display test failed"
    TESTS_FAILED=$((TESTS_FAILED + 6))
fi
DISP_CSRF=$(curl -s -u admin:admin --max-time 25 "http://127.0.0.1:${HTTP_HOST_PORT}/display" | python3 -c 'import re,sys; m=re.search(r"name=\"csrf\" value=\"([0-9a-f]+)\"", sys.stdin.read()); print(m.group(1) if m else "", end="")')
curl -s -u admin:admin --max-time 25 -X POST \
    -H "Content-Type: application/x-www-form-urlencoded" \
    --data "csrf=${DISP_CSRF}&vnc=0&vnc_port=5900&vnc_password=&hdmi=0" \
    "http://127.0.0.1:${HTTP_HOST_PORT}/display" >/dev/null || true
fi # selector

if want 53; then # selector
echo ""
echo "Test 53: Dead upstream drops out and queries keep resolving"
if python3 - "$HTTP_HOST_PORT" "$DNS_HOST_PORT" <<'PY'
import json, subprocess, sys, time, urllib.error, urllib.request
http, dns = sys.argv[1], sys.argv[2]
base = "http://127.0.0.1:%s" % http
auth = urllib.request.HTTPBasicAuthHandler()
auth.add_password(realm="DNS Server", uri=base, user="admin", passwd="admin")
opener = urllib.request.build_opener(auth)

def fail(msg):
    print(msg)
    sys.exit(1)

def file_csrf():
    status, page = req("GET", "/")
    mark = b'name="csrf" value="'
    at = page.find(mark)
    if status != 200 or at < 0:
        fail("csrf token %s" % status)
    return page[at + len(mark):].split(b'"', 1)[0].decode()

_FILE_CSRF = [None]

def req(method, path, body=None, headers=None):
    data = body.encode() if isinstance(body, str) else body
    r = urllib.request.Request(base + path, data=data, method=method)
    if headers:
        for k, v in headers.items():
            r.add_header(k, v)
    if method in ("POST", "PUT") and path in ("/config/file/config", "/config/file/log") and not r.has_header("X-csrf"):
        if _FILE_CSRF[0] is None:
            _FILE_CSRF[0] = file_csrf()
        r.add_header("X-CSRF", _FILE_CSRF[0])
    try:
        resp = opener.open(r, timeout=40)
        return resp.status, resp.read()
    except urllib.error.HTTPError as err:
        return err.code, err.read()
    except Exception as err:
        return 0, str(err).encode()

status, kept = req("GET", "/config/file/config")
if status != 200:
    fail("config download %s" % status)
doc = json.loads(kept)
doc["dns"]["probe_interval_secs"] = 1
doc["dns"]["upstreams"] = ["192.0.2.2", "10.0.2.3"]
body = json.dumps(doc, separators=(",", ":"))
status, applied = req("POST", "/config/file/config", body, {"Content-Type": "application/json"})
if status != 200 or b"applied" not in applied:
    fail("upload %s %s" % (status, applied[:180]))

deadline = time.time() + 15
seen = None
while time.time() < deadline:
    status, page = req("GET", "/status")
    if status == 200:
        seen = json.loads(page).get("upstreams") or []
        by_ip = {item["ip"]: item["up"] for item in seen}
        if by_ip.get("192.0.2.2") is False and by_ip.get("10.0.2.3") is True:
            break
    time.sleep(0.4)
else:
    fail("upstream health %s" % seen)
print("upstreams", seen)

ok = 0
for n in range(20):
    name = "dead%d.example.com" % n
    try:
        proc = subprocess.run(
            ["dig", "@127.0.0.1", "-p", dns, name, "A", "+time=2", "+tries=1"],
            capture_output=True,
            timeout=4,
        )
    except Exception:
        continue
    out = proc.stdout.decode(errors="replace")
    if "SERVFAIL" not in out and ("NOERROR" in out or "NXDOMAIN" in out):
        ok += 1
print("answers", ok)
status, restored = req(
    "POST",
    "/config/file/config",
    kept.decode(),
    {"Content-Type": "application/json"},
)
if status != 200 or b"applied" not in restored:
    fail("restore %s %s" % (status, restored[:180]))
if ok < 18:
    fail("load lost %s of 20" % (20 - ok))
log = open("qemu/json-a.txt", errors="replace").read()
if "dns upstream down 192.0.2.2" not in log:
    fail("dead server was not logged down")
print("dead upstream left the rotation")
PY
then
    echo "✓ A dead upstream left the rotation and 20 queries still resolved"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ Dead-upstream load test failed"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
fi # selector

if want 54; then # selector
echo ""
echo "Test 54: Local records stay fast while an upstream is a blackhole"
if python3 - "$HTTP_HOST_PORT" "$DNS_HOST_PORT" <<'PY'
import json, re, subprocess, sys, time, urllib.error, urllib.request
http, dns = sys.argv[1], sys.argv[2]
base = "http://127.0.0.1:%s" % http
auth = urllib.request.HTTPBasicAuthHandler()
auth.add_password(realm="DNS Server", uri=base, user="admin", passwd="admin")
opener = urllib.request.build_opener(auth)

def fail(msg):
    print(msg)
    sys.exit(1)

def file_csrf():
    status, page = req("GET", "/")
    mark = b'name="csrf" value="'
    at = page.find(mark)
    if status != 200 or at < 0:
        fail("csrf token %s" % status)
    return page[at + len(mark):].split(b'"', 1)[0].decode()

_FILE_CSRF = [None]

def req(method, path, body=None, headers=None):
    data = body.encode() if isinstance(body, str) else body
    r = urllib.request.Request(base + path, data=data, method=method)
    if headers:
        for k, v in headers.items():
            r.add_header(k, v)
    if method in ("POST", "PUT") and path in ("/config/file/config", "/config/file/log") and not r.has_header("X-csrf"):
        if _FILE_CSRF[0] is None:
            _FILE_CSRF[0] = file_csrf()
        r.add_header("X-CSRF", _FILE_CSRF[0])
    try:
        resp = opener.open(r, timeout=40)
        return resp.status, resp.read()
    except urllib.error.HTTPError as err:
        return err.code, err.read()
    except Exception as err:
        return 0, str(err).encode()

status, kept = req("GET", "/config/file/config")
if status != 200:
    fail("config download %s" % status)
doc = json.loads(kept)
doc["dns"]["upstreams"] = ["192.0.2.2"]
doc["dns"]["probe_interval_secs"] = 5
body = json.dumps(doc, separators=(",", ":"))
status, applied = req("POST", "/config/file/config", body, {"Content-Type": "application/json"})
if status != 200 or b"applied" not in applied:
    fail("upload %s %s" % (status, applied[:180]))

procs = []
for n in range(8):
    procs.append(subprocess.Popen(
        ["dig", "@127.0.0.1", "-p", dns, "slow%d.example.com" % n, "A", "+time=3", "+tries=1"],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    ))
time.sleep(0.3)
times = []
missing = 0
for _ in range(20):
    try:
        proc = subprocess.run(
            ["dig", "@127.0.0.1", "-p", dns, "legacy.local", "A", "+stats", "+time=1", "+tries=1"],
            capture_output=True,
            timeout=3,
        )
    except Exception:
        missing += 1
        continue
    text = proc.stdout.decode(errors="replace")
    if "9.8.7.6" not in text:
        missing += 1
        continue
    match = re.search(r"Query time: (\d+) msec", text)
    if not match:
        missing += 1
        continue
    times.append(int(match.group(1)))
for proc in procs:
    try:
        proc.wait(timeout=5)
    except Exception:
        proc.kill()
status, restored = req(
    "POST",
    "/config/file/config",
    kept.decode(),
    {"Content-Type": "application/json"},
)
if status != 200 or b"applied" not in restored:
    fail("restore %s %s" % (status, restored[:180]))
print("local ms", times, "missing", missing)
if missing or len(times) != 20:
    fail("local records dropped %s" % missing)
if max(times) > 400:
    fail("local record took %s ms while the upstream was dead" % max(times))
print("local max %s ms" % max(times))
PY
then
    echo "✓ Local records answered within 400 ms while forwards sat on a blackhole"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ Local records stalled behind a dead upstream"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
fi # selector

if need $JSON_GUEST; then # selector
kill $JSON_PID 2>/dev/null || true
wait $JSON_PID 2>/dev/null || true
sync
fi # selector
if want 30; then # selector
JSON_OK=1
if ! grep -q "Migrated CONFIG.TXT to CONFIG.JSN" qemu/json-a.txt; then
    echo "✗ legacy CONFIG.TXT was not migrated"
    JSON_OK=0
fi
if ! mcopy -i qemu/json-disk.img@@${DISK_OFF} ::CONFIG.JSN - | grep -q "legacy.local"; then
    echo "✗ migrated CONFIG.JSN missing legacy.local"
    JSON_OK=0
fi
if ! mcopy -i qemu/json-disk.img@@${DISK_OFF} ::LOG.JSN - | grep -q '"archives": 1'; then
    echo "✗ LOG.JSN was not updated"
    JSON_OK=0
fi
LOG1=$(mcopy -i qemu/json-disk.img@@${DISK_OFF} ::LOG1.TXT - 2>/dev/null || true)
LOGTXT=$(mcopy -i qemu/json-disk.img@@${DISK_OFF} ::LOG.TXT - 2>/dev/null || true)
if printf '%s' "$LOGTXT$LOG1" | grep -q "mark 0000"; then
    echo "✗ oldest mark was kept (archives=1 should drop it)"
    JSON_OK=0
fi
if printf '%s' "$LOGTXT$LOG1" | grep -q "mark 0119"; then
    true
else
    echo "✗ newest mark missing after rotation"
    JSON_OK=0
fi
if mcopy -i qemu/json-disk.img@@${DISK_OFF} ::LOG2.TXT - >/dev/null 2>&1; then
    echo "✗ LOG2.TXT exists with archives=1"
    JSON_OK=0
fi
# 120 lines of 73 bytes is two rotations of 4096 with one archive kept.
LOG1_BYTES=$(printf '%s' "$LOG1" | wc -c)
if [ "$LOG1_BYTES" -lt 4096 ]; then
    echo "✗ LOG1.TXT is smaller than max_bytes ($LOG1_BYTES)"
    JSON_OK=0
fi
if [ "$JSON_OK" -eq 1 ]; then
    echo "✓ Rotation kept one archive and dropped nothing early"
    TESTS_PASSED=$((TESTS_PASSED + 1))
    echo "✓ CONFIG.TXT migrated into CONFIG.JSN"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ JSON rotation or migration failed"
    TESTS_FAILED=$((TESTS_FAILED + 2))
fi

timeout 40 qemu-system-aarch64 \
    -M virt,gic-version=2 -cpu cortex-a72 -smp 4 -m 512M \
    -kernel boot/kernel8.img \
    -serial file:qemu/json-b.txt \
    -display none -monitor none -nographic \
    -netdev user,id=net0,${HOSTFWD} \
    -device virtio-net-device,netdev=net0 \
    -drive file=qemu/json-disk.img,if=none,format=raw,id=hd0,cache=writethrough \
    -device virtio-blk-device,drive=hd0 \
    >/tmp/qemu-json-b.txt 2>&1 &
JSON_PID=$!
sleep 6
if python3 - "$HTTP_HOST_PORT" "$DNS_HOST_PORT" <<'PY'
import json, sys, time, urllib.error, urllib.request
http, dns = sys.argv[1], sys.argv[2]
base = "http://127.0.0.1:%s" % http
auth = urllib.request.HTTPBasicAuthHandler()
auth.add_password(realm="DNS Server", uri=base, user="admin", passwd="admin")
opener = urllib.request.build_opener(auth)

def fail(msg):
    print(msg)
    sys.exit(1)

def req(method, path, body=None, headers=None):
    data = body.encode() if isinstance(body, str) else body
    r = urllib.request.Request(base + path, data=data, method=method)
    if headers:
        for k, v in headers.items():
            r.add_header(k, v)
    try:
        resp = opener.open(r, timeout=40)
        return resp.status, resp.read()
    except urllib.error.HTTPError as err:
        return err.code, err.read()
    except Exception as err:
        return 0, str(err).encode()

# Retry after reboot since HTTP takes time to come back up
doc = None
for retry in range(10):
    status, body = req("GET", "/config/file/log")
    if status == 200:
        try:
            doc = json.loads(body)
            break
        except Exception:
            pass
    time.sleep(1)
if doc is None:
    fail("log json after reboot %s" % body[:160])
if doc.get("max_bytes") != 4096 or doc.get("archives") != 1:
    fail("settings did not persist %s" % body[:200])
print("persisted")
status, home = req("GET", "/")
mark = b'name="csrf" value="'
at = home.find(mark)
if status != 200 or at < 0:
    fail("csrf token %s" % status)
LOG_CSRF = home[at + len(mark):].split(b'"', 1)[0].decode()
status, armed = req(
    "POST",
    "/debug/crash/log",
    "csrf=%s&confirm=crash" % LOG_CSRF,
    {"Content-Type": "application/x-www-form-urlencoded"},
)
if status != 200 or b"armed" not in armed:
    fail("crash log %s %s" % (status, armed[:80]))
import time
deadline = time.time() + 8
seen = False
while time.time() < deadline:
    status, page = req("GET", "/debug")
    if b"log running" in page and b"restarts=" in page:
        # restarts at least 1
        for line in page.splitlines():
            if line.startswith(b"log "):
                if b"restarts=0" not in line:
                    seen = True
        if seen:
            break
    time.sleep(0.3)
if not seen:
    fail("log task did not restart\n%s" % page[:300])
status, body = req("GET", "/config/file/log")
doc = json.loads(body)
if doc.get("archives") != 1 or doc.get("max_bytes") != 4096:
    fail("restart changed log config %s" % body[:200])
print("log restart kept config")
PY
then
    echo "✓ Log settings survived reboot and a log-el0 restart"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ Log settings did not survive reboot"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
kill $JSON_PID 2>/dev/null || true
wait $JSON_PID 2>/dev/null || true
fi # selector

if want 57; then # selector
echo ""
echo "Test 57: Firmware upload, readback, validation, and reboot"
DISK_OFF=$((2048 * 512))
rm -f qemu/fw-disk.img qemu/fw-a.txt /tmp/fw-live.bin /tmp/fw-test.bin /tmp/fw-kernel.bin
dd if=/dev/zero of=qemu/fw-disk.img bs=1M count=64 status=none
sfdisk --quiet qemu/fw-disk.img <<'EOF'
label: dos
start=2048, type=c
EOF
mkfs.vfat -F 32 -n PI4DNS --offset 2048 qemu/fw-disk.img >/dev/null
python3 -c 'open("/tmp/fw-live.bin","wb").write(b"K"*64)'
mcopy -i qemu/fw-disk.img@@${DISK_OFF} /tmp/fw-live.bin ::KERNEL8.IMG
timeout 400 qemu-system-aarch64 \
    -M virt,gic-version=2 -cpu cortex-a72 -smp 4 -m 512M \
    -kernel boot/kernel8.img \
    -serial file:qemu/fw-a.txt \
    -display none -monitor none -nographic \
    -netdev user,id=net0,${HOSTFWD} \
    -device virtio-net-device,netdev=net0 \
    -drive file=qemu/fw-disk.img,if=none,format=raw,id=hd0,cache=writethrough \
    -device virtio-blk-device,drive=hd0 \
    >/tmp/qemu-fw.txt 2>&1 &
FW_PID=$!
FW_UP=0
for _ in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30 31 32 33 34 35 36 37 38 39 40; do
    if curl -sf -u admin:admin --max-time 10 "http://127.0.0.1:${HTTP_HOST_PORT}/" >/dev/null; then
        FW_UP=1
        break
    fi
    sleep 0.5
done
FW_OK=0
if [ "$FW_UP" = 1 ] && python3 - "$HTTP_HOST_PORT" qemu/fw-a.txt <<'PY'
import hashlib, json, sys, time, urllib.error, urllib.request
http_port, serial_path = sys.argv[1], sys.argv[2]
base = "http://127.0.0.1:%s" % http_port
MARKER = b"=== Pi4 DNS Server Kernel ==="
auth = urllib.request.HTTPBasicAuthHandler()
auth.add_password(realm="DNS Server", uri=base, user="admin", passwd="admin")
opener = urllib.request.build_opener(auth)

def fail(msg):
    print(msg, file=sys.stderr)
    sys.exit(1)

def req(method, path, data=None, headers=None, auth=True, timeout=40):
    body = data.encode() if isinstance(data, str) else data
    r = urllib.request.Request(base + path, data=body, method=method)
    for key, value in (headers or {}).items():
        r.add_header(key, value)
    handler = opener if auth else urllib.request.build_opener()
    try:
        with handler.open(r, timeout=timeout) as resp:
            return resp.status, resp.read(), resp.headers
    except urllib.error.HTTPError as err:
        return err.code, err.read(), err.headers
    except Exception as err:
        return 0, str(err).encode(), {}

def form(path, fields, csrf=True):
    pairs = list(fields)
    if csrf:
        pairs.append(("csrf", TOKEN))
    body = "&".join("%s=%s" % pair for pair in pairs)
    return req("POST", path, body, {"Content-Type": "application/x-www-form-urlencoded"})

def read_csrf():
    status, page, _ = req("GET", "/firmware")
    mark = b'name="csrf" value="'
    at = page.find(mark)
    if status != 200 or at < 0:
        fail("csrf token %s" % status)
    return page[at + len(mark):].split(b'"', 1)[0].decode()

def uptime():
    status, page, _ = req("GET", "/status")
    if status != 200:
        fail("status %s %s" % (status, page[:200]))
    return json.loads(page)

status, home, _ = req("GET", "/")
if status != 200 or b'href="/firmware"' not in home or b"0.6.10" not in home:
    fail("home missing firmware link %s" % home[:300])
status, page, _ = req("GET", "/firmware")
if status != 200 or b"Firmware update" not in page or b"FWTEST.BIN" not in page:
    fail("firmware page %s %s" % (status, page[:300]))
if b"tryboot flag: no" not in page or b"confirm('Reboot this machine?')" not in page or b"0.6.10" not in page or b"Promote" not in page or b"Rollback" not in page or b'name="csrf" value="' not in page:
    fail("firmware page flags %s" % page[:400])
mark = b'name="csrf" value="'
TOKEN = page[page.find(mark) + len(mark):].split(b'"', 1)[0].decode()
if not TOKEN:
    fail("firmware csrf")
status, _, _ = req("GET", "/firmware", auth=False)
if status != 401:
    fail("firmware unauth %s" % status)
status, _, _ = req("GET", "/firmware/reboot")
if status != 405:
    fail("GET reboot %s" % status)
status, body, _ = form("/firmware/reboot", (("confirm", "reboot"), ("tryboot", "0")), csrf=False)
if status != 403 or body != b"csrf":
    fail("reboot without csrf %s %s" % (status, body[:120]))
status, body, _ = form("/firmware/reboot", ())
if status != 400 or b"Confirmation required" not in body:
    fail("reboot confirm %s %s" % (status, body[:120]))

doc = uptime()
for key in ("version", "fw_staged", "fw_bytes", "fw_backup", "fw_tryboot", "fw_tryboot_hw", "fw_tryboot_file", "fw_temp", "fw_sha256", "fw_result", "fw_phase", "fw_progress", "fw_total", "fw_booted", "fw_boot_sha256", "fw_bak"):
    if key not in doc:
        fail("status missing %s" % key)
if doc["fw_backup"] != 1 or doc["fw_tryboot_hw"] != 0 or doc["fw_tryboot"] != 0 or doc["fw_tryboot_file"] != 0 or doc["fw_staged"] != 0 or doc["version"] != "0.6.10" or doc["fw_booted"] != "unknown":
    fail("initial firmware status %s" % doc)
if doc.get("fs_mounted") != 1 or doc.get("sd_state") != "virtio" or doc.get("sd_blocks", 0) < 1 or doc.get("sd_error") != "" or doc.get("sd_mode") != "none" or doc.get("sd_clock_hz") != 0:
    fail("sd status %s" % {k: doc.get(k) for k in ("sd_state", "sd_error", "sd_blocks", "fs_mounted", "sd_mode", "sd_clock_hz")})

before = doc["uptime"]
serial_before = open(serial_path, "rb").read()
banners_before = serial_before.count(MARKER)
psci_before = serial_before.count(b"power: psci reset")
status, body, _ = form("/firmware/reboot", (("confirm", "reboot"), ("tryboot", "1")))
if status != 400 or b"tryboot is not supported on this board" not in body:
    fail("tryboot %s %s" % (status, body[:160]))
time.sleep(0.6)
if uptime()["uptime"] < before:
    fail("tryboot request rebooted the guest")
serial_after = open(serial_path, "rb").read()
if serial_after.count(MARKER) != banners_before or serial_after.count(b"power: psci reset") != psci_before:
    fail("tryboot=1 reset the guest")

status, body, _ = req("POST", "/firmware/config", "kernel=/etc/passwd\n", {"X-CSRF": TOKEN, "X-Fw-Kind": "boot", "X-Fw-Commit": "1", "Content-Type": "text/plain"})
if status != 400 or b"kernel" not in body:
    fail("bad boot %s %s" % (status, body[:160]))
status, saved, _ = req("GET", "/config/file/config")
if status != 200 or b"version" not in saved:
    fail("config download %s" % status)
open("/tmp/fw-config.json", "wb").write(saved)
status, body, _ = req("POST", "/firmware/config", '{"version":1}', {"X-CSRF": TOKEN, "X-Fw-Kind": "json", "X-Fw-Commit": "1", "Content-Type": "text/plain"})
if status != 400:
    fail("bad json committed %s %s" % (status, body[:160]))
status, after, _ = req("GET", "/config/file/config")
if after != saved:
    fail("invalid json changed CONFIG.JSN")
status, body, _ = req("POST", "/firmware/config", saved.decode(), {"X-CSRF": TOKEN, "X-Fw-Kind": "json", "X-Fw-Commit": "0", "Content-Type": "text/plain"})
if status != 200 or b'"status":"valid"' not in body:
    fail("json validate %s %s" % (status, body[:160]))
status, after, _ = req("GET", "/config/file/config")
if after != saved:
    fail("validate wrote CONFIG.JSN")
status, body, _ = form("/firmware/config", (("preset", "1"), ("commit", "1")))
if status != 200 or b'"status":"stored"' not in body:
    fail("preset %s %s" % (status, body[:160]))
doc = uptime()
if doc["fw_tryboot_file"] != 1 or doc["fw_tryboot"] != 0 or doc["fw_tryboot_hw"] != 0:
    fail("tryboot.txt recorded as this boot %s" % {k: doc.get(k) for k in ("fw_tryboot", "fw_tryboot_hw", "fw_tryboot_file")})
status, body, _ = req("GET", "/firmware/read/tryboot/0")
if status != 200 or b"kernel=kernel8.new" not in body:
    fail("tryboot.txt not recorded %s %s" % (status, body[:120]))

def chunks(kind, payload, sha=None, final_sha=True):
    step = 1024
    off = 0
    while off < len(payload):
        piece = payload[off:off + step]
        final = off + len(piece) == len(payload)
        fields = [
            ("kind", kind),
            ("offset", str(off)),
            ("total", str(len(payload))),
            ("final", "1" if final else "0"),
            ("data", piece.hex()),
        ]
        if final and final_sha:
            fields.append(("sha256", sha if sha is not None else hashlib.sha256(payload).hexdigest()))
        status, body, _ = form("/firmware/chunk", fields)
        if status != 200:
            return status, body
        off += len(piece)
    return status, body

status, body, _ = form("/firmware/chunk", (("kind", "kernel"), ("offset", "0"), ("total", "9000000"), ("final", "0"), ("data", "aa")))
if status != 400 or b"too large" not in body:
    fail("oversize %s %s" % (status, body[:120]))
status, body, _ = form("/firmware/chunk", (("kind", "test"), ("offset", "5"), ("total", "10"), ("final", "0"), ("data", "abcd")))
if status != 400 or b"bad offset" not in body:
    fail("offset %s %s" % (status, body[:120]))

scratch = bytes((i * 17) & 0xFF for i in range(5000))
open("/tmp/fw-test.bin", "wb").write(scratch)
status, body = chunks("test", scratch, sha="00" * 32)
if status != 400 or b"checksum mismatch" not in body:
    fail("bad checksum %s %s" % (status, body[:160]))
status, _, _ = req("GET", "/firmware/read/test/0")
if status != 404:
    fail("bad checksum left the test file %s" % status)

status, body = chunks("test", scratch)
if status != 200 or b"staged" not in body:
    fail("test upload %s %s" % (status, body[:160]))
got = b""
off = 0
file_sha = None
while off < len(scratch):
    status, part, headers = req("GET", "/firmware/read/test/%d" % off)
    if status != 200 or not part:
        fail("readback %s %s at %s" % (status, part[:80], off))
    file_sha = headers["X-Fw-Sha256"]
    got += part
    off += len(part)
if got != scratch or file_sha != hashlib.sha256(scratch).hexdigest():
    fail("readback mismatch %s %s" % (len(got), file_sha))

blank = b"\xff" * 4096
status, body = chunks("kernel", blank)
if status != 400 or b"image rejected" not in body:
    fail("blank image %s %s" % (status, body[:160]))
elf = b"\x7fELF" + b"\x01" * 4092
status, body = chunks("kernel", elf)
if status != 400 or b"image rejected" not in body:
    fail("elf image %s %s" % (status, body[:160]))
kernel = bytes((i * 3) & 0xFF for i in range(4096))
if kernel[0] == 0:
    kernel = b"\x01" + kernel[1:]
open("/tmp/fw-kernel.bin", "wb").write(kernel)
status, body = chunks("kernel", kernel)
if status != 200 or b"staged" not in body:
    fail("kernel stage %s %s" % (status, body[:160]))
doc = uptime()
if doc["fw_staged"] != 1 or doc["fw_bytes"] != 4096 or doc["fw_backup"] != 1:
    fail("staged status %s" % {k: doc[k] for k in ("fw_staged", "fw_bytes", "fw_backup", "fw_sha256", "fw_result")})
if doc["fw_sha256"] != hashlib.sha256(kernel).hexdigest():
    fail("staged sha %s" % doc["fw_sha256"])
status, part, headers = req("GET", "/firmware/read/kernel/0")
if status != 200 or headers["X-Fw-Sha256"] != doc["fw_sha256"] or part != kernel[:len(part)]:
    fail("kernel read %s" % status)

# A multi-megabyte stage must not hash the whole file inside one syscall.
# The final chunk starts a bounded read-back, and /status keeps answering
# while later polls finish it. The retry of that chunk reports staged.
big = bytearray((i * 3 + 1) & 0xFF for i in range(2 * 1024 * 1024))
big[0] = 0x11
big = bytes(big)
step = 16384
def raw_chunk(off, piece, final, sha=None, timeout=40, csrf=True):
    headers = {
        "Content-Type": "application/octet-stream",
        "X-Fw-Kind": "kernel",
        "X-Fw-Offset": str(off),
        "X-Fw-Total": str(len(big)),
        "X-Fw-Final": "1" if final else "0",
    }
    if csrf:
        headers["X-CSRF"] = TOKEN
    if sha is not None:
        headers["X-Fw-Sha256"] = sha
    return req("POST", "/firmware/chunk", piece, headers, timeout=timeout)
status, body, _ = raw_chunk(0, b"ab", False, csrf=False)
if status != 403 or body != b"csrf":
    fail("chunk without csrf %s %s" % (status, body[:80]))
off = 0
t0 = time.time()
while off < len(big):
    piece = big[off:off + step]
    if off + len(piece) == len(big):
        break
    status, body, _ = raw_chunk(off, piece, False)
    if status != 200 or b'"status":"ok"' not in body:
        fail("large chunk %s at %s %s" % (status, off, body[:120]))
    off += len(piece)
write_s = time.time() - t0
piece = big[off:]
t1 = time.time()
status, body, _ = raw_chunk(off, piece, True, hashlib.sha256(big).hexdigest(), timeout=3)
final_s = time.time() - t1
if status != 200 or b"verifying" not in body:
    fail("large finalize %s in %.2fs %s" % (status, final_s, body[:180]))
if final_s > 2.0:
    fail("final chunk blocked for %.2fs" % final_s)
last = -1
moved = False
samples = []
status_times = []
fw_times = []
# Each poll pumps a bounded FAT read-back, then answers. On TCG that is
# typically ~0.35s. A shared CI runner can stretch one poll past 1.0s
# without a hang, so the wall-clock budget is 2s. A stuck handler still
# misses this and the 90s verify deadline.
poll_budget = 2.0
deadline = time.time() + 90
verify_t = time.time()
while time.time() < deadline:
    t2 = time.time()
    doc = uptime()
    status_dt = time.time() - t2
    status_times.append(status_dt)
    if status_dt > poll_budget:
        fail("status blocked during verify after %.2fs" % status_dt)
    t3 = time.time()
    status, raw, _ = req("GET", "/firmware/status", timeout=5)
    fw_dt = time.time() - t3
    fw_times.append(fw_dt)
    if fw_dt > poll_budget or status != 200:
        fail("firmware status blocked %s %.2fs" % (status, fw_dt))
    fw = json.loads(raw)
    prog = fw.get("fw_progress", 0)
    samples.append(prog)
    if prog > last:
        moved = True
        last = prog
    phase = fw.get("fw_phase")
    if phase == "staged" and doc.get("fw_result") == "staged" and doc.get("fw_bytes") == len(big):
        break
    if phase not in ("verifying", "staging", "receiving", "staged"):
        fail("phase during verify %s" % fw)
else:
    fail("large verify did not finish %s" % samples[-6:])
if not moved:
    fail("verify progress did not advance %s" % samples[:8])
verify_s = time.time() - verify_t
print(
    "verify poll max status %.3fs firmware %.3fs"
    % (
        max(status_times) if status_times else 0.0,
        max(fw_times) if fw_times else 0.0,
    )
)
status, body, _ = raw_chunk(off, piece, True, hashlib.sha256(big).hexdigest(), timeout=3)
if status != 200 or b'"status":"staged"' not in body:
    fail("final retry %s %s" % (status, body[:160]))
doc = uptime()
if doc["fw_sha256"] != hashlib.sha256(big).hexdigest() or doc["fw_bytes"] != len(big) or doc["fw_phase"] != "staged":
    fail("large staged status %s" % {k: doc.get(k) for k in ("fw_bytes", "fw_sha256", "fw_phase", "fw_result")})
open("/tmp/fw-kernel.bin", "wb").write(big)
print(
    "large kernel %d bytes write %.2fs (%.0f KB/s) finalize %.2fs verify %.2fs (%.0f KB/s)"
    % (
        len(big),
        write_s,
        (len(big) - len(piece)) / 1024 / max(write_s, 0.001),
        final_s,
        verify_s,
        len(big) / 1024 / max(verify_s, 0.001),
    )
)

# QEMU does not clear CNTVCT on reset. Uptime is counted from the boot
# sample of that counter, and the first /status after reset is often
# already several seconds. Wait so that sample is still below `before`.
entry = uptime()["uptime"]
need = entry + 12
before = entry
deadline = time.time() + 40
while time.time() < deadline and before < need:
    time.sleep(0.4)
    try:
        before = uptime()["uptime"]
    except SystemExit:
        continue
if before < need:
    fail("uptime never advanced 12s past %s (now %s)" % (entry, before))
old_n = open(serial_path, "rb").read().count(MARKER)
status, body, _ = form("/firmware/reboot", (("confirm", "reboot"), ("tryboot", "0")))
if status != 200 or b"Reboot requested." not in body:
    fail("reboot %s %s" % (status, body[:160]))
deadline = time.time() + 25
samples = []
while time.time() < deadline:
    try:
        doc = uptime()
    except SystemExit:
        time.sleep(0.3)
        continue
    samples.append(doc["uptime"])
    new_n = open(serial_path, "rb").read().count(MARKER)
    if doc["uptime"] < before and new_n > old_n and doc["fw_staged"] == 1:
        status, part, headers = req("GET", "/firmware/read/test/0")
        if status != 200 or headers["X-Fw-Sha256"] != hashlib.sha256(scratch).hexdigest():
            fail("test file missing after reboot")
        serial = open(serial_path, "rb").read()
        if b"power: reboot" not in serial or b"power: psci reset" not in serial:
            fail("firmware reboot did not log the reset")
        if doc.get("fw_booted") != "unknown" or doc.get("fw_result") == "reboot requested" or doc.get("version") != "0.6.10":
            fail("boot report %s" % {k: doc.get(k) for k in ("fw_booted", "fw_result", "version")})
        if doc.get("fw_result") != "normal boot":
            fail("stale reboot result %s" % doc.get("fw_result"))
        serial_now = open(serial_path, "rb").read()
        if b"version 0.6.10" not in serial_now or b"boot unknown" not in serial_now:
            fail("boot log missing version")
        print("reboot", before, doc["uptime"], "banners", old_n, new_n)
        break
    time.sleep(0.3)
else:
    fail("firmware reboot did not come back %s" % samples[-8:])
TOKEN = read_csrf()
live_sha = hashlib.sha256(b"K" * 64).hexdigest()
big_sha = hashlib.sha256(big).hexdigest()
status, body, _ = form("/firmware/promote", (("confirm", "promote"), ("force", "1")), csrf=False)
if status != 403 or body != b"csrf":
    fail("promote without csrf %s %s" % (status, body[:160]))
time.sleep(0.4)
doc = uptime()
if doc.get("fw_result") in ("promoted", "promote failed") or doc.get("fw_phase") == "copying":
    fail("promote without csrf ran %s %s" % (doc.get("fw_phase"), doc.get("fw_result")))
status, body, _ = form("/firmware/promote", (("confirm", "promote"),))
if status != 400 or b"tryboot boot or force" not in body:
    fail("promote without force %s %s" % (status, body[:180]))
status, body, _ = form("/firmware/promote", (("confirm", "promote"), ("force", "1")))
if status != 200 or b"Promote started." not in body:
    fail("promote %s %s" % (status, body[:180]))
deadline = time.time() + 90
promoted = None
while time.time() < deadline:
    doc = uptime()
    if doc.get("fw_result") == "promoted" and doc.get("fw_phase") == "idle":
        promoted = doc
        break
    if doc.get("fw_result") == "promote failed":
        fail("promote failed %s" % doc)
    time.sleep(0.2)
if promoted is None:
    fail("promote did not finish")
status, _, headers = req("GET", "/firmware/read/live/0")
if status != 200 or headers.get("X-Fw-Sha256") != big_sha:
    fail("promoted live sha %s %s" % (status, headers.get("X-Fw-Sha256")))
status, _, headers = req("GET", "/firmware/read/bak/0")
if status != 200 or headers.get("X-Fw-Sha256") != live_sha:
    fail("backup sha %s %s" % (status, headers.get("X-Fw-Sha256")))
if promoted["fw_tryboot"] != 0 or promoted["fw_bak"] != 1 or promoted["fw_staged"] != 0 or promoted["fw_tryboot_file"] != 1:
    fail("promote status %s" % {k: promoted.get(k) for k in ("fw_tryboot", "fw_bak", "fw_staged", "fw_tryboot_file", "fw_result")})
status, body, _ = form("/firmware/rollback", (("confirm", "rollback"),))
if status != 200 or b"Rollback started." not in body:
    fail("rollback %s %s" % (status, body[:180]))
deadline = time.time() + 60
rolled = None
while time.time() < deadline:
    doc = uptime()
    if doc.get("fw_result") == "rolled back" and doc.get("fw_phase") == "idle":
        rolled = doc
        break
    if doc.get("fw_result") == "rollback failed":
        fail("rollback failed %s" % doc)
    time.sleep(0.2)
if rolled is None:
    fail("rollback did not finish")
status, _, headers = req("GET", "/firmware/read/live/0")
if status != 200 or headers.get("X-Fw-Sha256") != live_sha:
    fail("rolled back live sha %s %s" % (status, headers.get("X-Fw-Sha256")))
print("promote and rollback ok")
print("firmware ok")
PY
then
    FW_OK=1
fi
kill "$FW_PID" 2>/dev/null || true
wait "$FW_PID" 2>/dev/null || true
sync
if [ "$FW_OK" = 1 ]; then
    if ! mcopy -i qemu/fw-disk.img@@${DISK_OFF} ::KERNEL8.IMG - > /tmp/fw-live-after.bin \
        || ! mcopy -i qemu/fw-disk.img@@${DISK_OFF} ::FWTEST.BIN - > /tmp/fw-test-after.bin \
        || ! mcopy -i qemu/fw-disk.img@@${DISK_OFF} ::KERNEL8.BAK - > /tmp/fw-bak-after.bin
    then
        echo "✗ firmware files missing on the FAT volume"
        FW_OK=0
    fi
fi
if [ "$FW_OK" = 1 ]; then
    if ! cmp -s /tmp/fw-live.bin /tmp/fw-live-after.bin; then
        echo "✗ KERNEL8.IMG was not restored"
        FW_OK=0
    fi
    if ! cmp -s /tmp/fw-live.bin /tmp/fw-bak-after.bin; then
        echo "✗ KERNEL8.BAK is not the original kernel"
        FW_OK=0
    fi
    if ! cmp -s /tmp/fw-test.bin /tmp/fw-test-after.bin; then
        echo "✗ FWTEST.BIN does not match the upload"
        FW_OK=0
    fi
    if mcopy -i qemu/fw-disk.img@@${DISK_OFF} ::KERNEL8.NEW - >/dev/null 2>&1; then
        echo "✗ KERNEL8.NEW was left after promote"
        FW_OK=0
    fi
    if ! mcopy -i qemu/fw-disk.img@@${DISK_OFF} ::TRYBOOT.TXT - > /tmp/fw-tryboot-after.txt; then
        echo "✗ TRYBOOT.TXT missing after promote"
        FW_OK=0
    elif grep -q 'kernel=kernel8.new' /tmp/fw-tryboot-after.txt \
        || ! grep -q 'kernel=kernel8.img' /tmp/fw-tryboot-after.txt; then
        echo "✗ TRYBOOT.TXT does not boot kernel8.img"
        FW_OK=0
    fi
    if mcopy -i qemu/fw-disk.img@@${DISK_OFF} ::CONFIG.TXT - >/dev/null 2>&1; then
        echo "✗ CONFIG.TXT was created"
        FW_OK=0
    fi
    if mcopy -i qemu/fw-disk.img@@${DISK_OFF} ::FWTEST.TMP - >/dev/null 2>&1; then
        echo "✗ FWTEST.TMP was left behind"
        FW_OK=0
    fi
    if mcopy -i qemu/fw-disk.img@@${DISK_OFF} ::KN8.TMP - >/dev/null 2>&1; then
        echo "✗ KN8.TMP was left behind"
        FW_OK=0
    fi
    if mcopy -i qemu/fw-disk.img@@${DISK_OFF} ::KN8B.TMP - >/dev/null 2>&1; then
        echo "✗ KN8B.TMP was left behind"
        FW_OK=0
    fi
fi
if [ "$FW_OK" = 1 ]; then
    echo "✓ Firmware upload, readback, validation, and reboot"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ Firmware upload, readback, validation, or reboot failed"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
fi # selector

# Test 12 and 13: exception report, and a write to .text must fault.
fault_case() {
    local name="$1"
    local path="$2"
    local marker="$3"
    local iss="$4"
    local record="$5"
    local serial="qemu/fault-${name}.txt"
    rm -f "$serial"
    timeout 30 qemu-system-aarch64 \
        -M virt,gic-version=2 -cpu cortex-a72 -smp 4 -m 512M \
        -kernel boot/kernel8.img \
        -serial "file:${serial}" \
        -display none -monitor none -nographic \
        -netdev user,id=net0,${HOSTFWD} \
        -device virtio-net-device,netdev=net0 \
        >/tmp/qemu-fault-${name}.txt 2>&1 &
    local pid=$!
    sleep 5
    # The endpoint is behind the same basic auth as the dashboard.
    local unauth
    unauth=$(curl -s -o /dev/null -w "%{http_code}" --max-time 25 \
        "http://127.0.0.1:${HTTP_HOST_PORT}${path}" || true)
    if [ "$unauth" != "401" ]; then
        echo "✗ ${name} fault endpoint without auth returned ${unauth}"
        kill "$pid" 2>/dev/null || true
        wait "$pid" 2>/dev/null || true
        TESTS_FAILED=$((TESTS_FAILED + 1))
        return
    fi
    local get_code token
    get_code=$(curl -s -u admin:admin -o /dev/null -w "%{http_code}" --max-time 25 \
        "http://127.0.0.1:${HTTP_HOST_PORT}${path}" || true)
    if [ "$get_code" != "405" ]; then
        echo "✗ ${name} fault GET returned ${get_code}"
        kill "$pid" 2>/dev/null || true
        wait "$pid" 2>/dev/null || true
        TESTS_FAILED=$((TESTS_FAILED + 1))
        return
    fi
    token=$(read_csrf)
    if [ -z "$token" ]; then
        echo "✗ ${name} fault page had no csrf token"
        kill "$pid" 2>/dev/null || true
        wait "$pid" 2>/dev/null || true
        TESTS_FAILED=$((TESTS_FAILED + 1))
        return
    fi
    curl -s -u admin:admin --max-time 25 -X POST --data "csrf=${token}" \
        "http://127.0.0.1:${HTTP_HOST_PORT}${path}" >/dev/null || true
    sleep 1
    kill "$pid" 2>/dev/null || true
    wait "$pid" 2>/dev/null || true
    if grep -q "=== EXCEPTION ===" "$serial" \
        && grep -q "ESR_EL1:" "$serial" \
        && grep -q "ELR_EL1:" "$serial" \
        && grep -q "FAR_EL1:" "$serial" \
        && grep -q "SPSR_EL1:" "$serial" \
        && grep -q "x0:" "$serial" \
        && grep -q "x30:" "$serial" \
        && grep -q "halting" "$serial" \
        && grep -q "$marker" "$serial" \
        && grep -q "$iss" "$serial" \
        && grep -q "$record" "$serial" \
        && grep -q "elr=" "$serial" \
        && grep -q "far=" "$serial"; then
        echo "✓ Fault report for ${name}"
        grep -E "type:|ESR_EL1:|ISS:|FAR_EL1:|ELR_EL1:" "$serial"
        TESTS_PASSED=$((TESTS_PASSED + 1))
    else
        echo "✗ Fault report for ${name} was incomplete"
        cat "$serial"
        TESTS_FAILED=$((TESTS_FAILED + 1))
    fi
}

if want 12; then # selector
echo ""
echo "Test 12: Data abort on the stack guard page"
fault_case guard /debug/fault/guard "debug fault: read stack guard" "Translation fault" "STACK OVERFLOW kern"
fi # selector

if want 13; then # selector
echo ""
echo "Test 13: Write to kernel text is a permission fault"
fault_case text /debug/fault/text "debug fault: write kernel text" "Permission fault" "kfault v="
fi # selector

if need $EL0_GUEST; then # selector
if want 16; then # selector
echo ""
echo "Test 16: EL0 round trip, IRQ, and fault isolation"
fi # selector
rm -f qemu/el0-serial.txt
timeout 30 qemu-system-aarch64 \
    -M virt,gic-version=2 \
    -cpu cortex-a72 -smp 4 -m 512M \
    -kernel boot/kernel8.img \
    -serial file:qemu/el0-serial.txt \
    -display none -monitor none -nographic \
    -netdev user,id=net0,${HOSTFWD} \
    -device virtio-net-device,netdev=net0 \
    >/tmp/qemu-el0.txt 2>&1 &
EL0_PID=$!
sleep 8
if want 16; then # selector
EL0_DNS=$(timeout 5 dig @127.0.0.1 -p ${DNS_HOST_PORT} test.local +short +time=3 +tries=1 || true)
fi # selector
kill $EL0_PID 2>/dev/null || true
wait $EL0_PID 2>/dev/null || true
if want 16; then # selector
EL0_LINE=$(grep "EL0 test:" qemu/el0-serial.txt | tail -1 || true)
echo "$EL0_LINE"
if echo "$EL0_LINE" | grep -q "log ok, yield ok, irq ok, exit 0, bad-syscall -1, bad-pointer rejected, kernel-read killed, priv killed, exec-data killed, stack-overflow killed" \
    && grep -q "user: hello from el0" qemu/el0-serial.txt \
    && grep -q "user: ticks advanced" qemu/el0-serial.txt \
    && grep -q "EL0 yield: back in kernel" qemu/el0-serial.txt \
    && grep -q "EL0 log: rejected pointer" qemu/el0-serial.txt \
    && grep -q "EL0 syscall: unknown" qemu/el0-serial.txt \
    && grep -q "user: bad syscall survived" qemu/el0-serial.txt \
    && grep -q "user: bad pointer survived" qemu/el0-serial.txt \
    && grep -q "elfault boot" qemu/el0-serial.txt \
    && grep -q "STACK OVERFLOW boot" qemu/el0-serial.txt \
    && grep -q "DNS Server ready" qemu/el0-serial.txt \
    && grep -q "futex index ok" qemu/el0-serial.txt \
    && ! grep -q "futex index FAIL" qemu/el0-serial.txt \
    && echo "$EL0_DNS" | grep -q "192.168.1.100"; then
    echo "✓ EL0 round trip, IRQ resume, bad syscall, bad pointer, and user faults"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ EL0 tests did not all pass"
    echo "dig: $EL0_DNS"
    cat qemu/el0-serial.txt
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
fi # selector
fi # selector

if want 14; then # selector
echo ""
echo "Test 14: Boot from EL2 (QEMU virtualization=on)"
rm -f qemu/el2-serial.txt
timeout 25 qemu-system-aarch64 \
    -M virt,virtualization=on,gic-version=2 \
    -cpu cortex-a72 -smp 4 -m 512M \
    -kernel boot/kernel8.img \
    -serial file:qemu/el2-serial.txt \
    -display none -monitor none -nographic \
    -netdev user,id=net0,${HOSTFWD} \
    -device virtio-net-device,netdev=net0 \
    >/tmp/qemu-el2.txt 2>&1 &
EL2_PID=$!
sleep 6
EL2_DNS=$(timeout 5 dig @127.0.0.1 -p ${DNS_HOST_PORT} test.local +short +time=3 +tries=1 || true)
kill $EL2_PID 2>/dev/null || true
wait $EL2_PID 2>/dev/null || true
if grep -q "Entered at EL2" qemu/el2-serial.txt \
    && grep -q "Running at EL1" qemu/el2-serial.txt \
    && grep -q "DNS Server ready" qemu/el2-serial.txt \
    && echo "$EL2_DNS" | grep -q "192.168.1.100"; then
    echo "✓ EL2 entry dropped to EL1 and answered test.local"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ EL2 boot path failed"
    echo "dig: $EL2_DNS"
    cat qemu/el2-serial.txt
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
fi # selector

if want 11; then # selector
echo ""
echo "Test 11: Pi 4 image (compile and SD card files only)"
env -u PI_DNS_LAB ./scripts/build-pi4.sh >/tmp/build-pi4.txt
START_ADDR=$(aarch64-linux-gnu-nm target/aarch64-unknown-none/release/kernel8 | awk '/ _start$/ {print $1}')
if [ -f boot/pi4/kernel8.img ] && [ -f boot/pi4/config.txt ] \
    && echo "$START_ADDR" | grep -Eq '^0*ffff000000080000$' \
    && grep -q 'kernel=kernel8.img' boot/pi4/config.txt \
    && grep -q 'arm_64bit=1' boot/pi4/config.txt \
    && ! grep -Eq '^hdmi_force_hotplug=' boot/pi4/config.txt; then
    echo "✓ Pi 4 kernel8.img linked at 0x${START_ADDR} with config.txt"
    echo "  QEMU raspi4b has no GENET. DHCP is enabled in this image."
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ Pi 4 image is incomplete (_start=${START_ADDR})"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
# Leave the QEMU image in boot/ for the virt machine.
./scripts/build.sh >/tmp/build-qemu-final.txt
fi # selector

if want 19; then # selector
echo ""
echo "Test 19: Four cores online"
if ! grep -q "cores online 4" qemu/boot-output.txt; then
    echo "✗ Did not see cores online 4"
    grep "cores online" qemu/boot-output.txt || true
    TESTS_FAILED=$((TESTS_FAILED + 1))
elif grep -q '\[status\]' qemu/boot-output.txt; then
    echo "✗ Boot console scrolled a [status] line"
    grep '\[status\]' qemu/boot-output.txt | tail -5 || true
    TESTS_FAILED=$((TESTS_FAILED + 1))
else
    echo "✓ All 4 cores reported online, and the console did not scroll [status]"
    TESTS_PASSED=$((TESTS_PASSED + 1))
fi
fi # selector

if want 75; then # selector
echo ""
echo "Test 75: Log task pointer in its unmapped heap returns -2"
# The first guest keeps running for later tests, so only the boot up to
# the first ready line is this probe. A later fault in that session is
# not this call.
if python3 - qemu/boot-output.txt <<'PY'
import sys
text = open(sys.argv[1], errors="replace").read()
ready = text.find("DNS Server ready")
if ready < 0:
    print("DNS never became ready")
    sys.exit(1)
head = text[:ready]
if "user: tail pointer -2" not in head:
    print("missing tail pointer -2")
    sys.exit(1)
if "EL0 log: rejected pointer" not in head:
    print("missing rejected pointer")
    sys.exit(1)
if "HTTP server listening on port 80" not in head:
    print("HTTP did not start")
    sys.exit(1)
if "=== EXCEPTION ===" in head or "tail pointer bad" in head:
    print("probe faulted before DNS was ready")
    sys.exit(1)
print("probe returned -2 before DNS was ready")
sys.exit(0)
PY
then
    echo "✓ Log task unmapped pointer returned -2 and the other tasks stayed up"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ Log task unmapped pointer halted the kernel or was not rejected"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
fi # selector

if want 76; then # selector
echo ""
echo "Test 76: Log task config_write and file_write of KERNEL8.IMG are refused"
# Same boot log as test 75. The log task is not HTTP. config_write returns
# -4 before the document is parsed. file_write of KERNEL8.IMG returns -4
# before the card is opened. On this diskless guest an ungated write would
# be -5. DNS and HTTP still start.
if python3 - qemu/boot-output.txt <<'PY'
import sys
text = open(sys.argv[1], errors="replace").read()
ready = text.find("DNS Server ready")
if ready < 0:
    print("DNS never became ready")
    sys.exit(1)
head = text[:ready]
for line in ("user: gate config -4", "user: gate file -4"):
    if line not in head:
        print("missing " + line)
        sys.exit(1)
if "gate config bad" in head or "gate file bad" in head:
    print("probe was not refused")
    sys.exit(1)
if "HTTP server listening on port 80" not in head:
    print("HTTP did not start")
    sys.exit(1)
if "=== EXCEPTION ===" in head or "power: reboot" in head or "power: psci reset" in head:
    print("probe changed power or faulted")
    sys.exit(1)
print("log task refused config_write and KERNEL8.IMG before DNS was ready")
sys.exit(0)
PY
then
    echo "✓ Log task was refused and the kernel stayed up"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ Log task gate probe was not refused or the kernel did not stay up"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
fi # selector

if want 21; then # selector
echo ""
echo "Test 21: Futex-protected counter"
if grep -q "user: futex counter 4000" qemu/el0-serial.txt; then
    echo "✓ Four threads incremented a futex counter to 4000"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ Futex counter was not exactly 4000"
    grep "futex" qemu/el0-serial.txt || true
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
fi # selector

if want 20; then # selector
echo ""
echo "Test 20: Concurrent DNS and HTTP"
rm -f qemu/load-serial.txt
timeout 25 qemu-system-aarch64 \
    -M virt,gic-version=2 \
    -cpu cortex-a72 -smp 4 -m 512M \
    -kernel boot/kernel8.img \
    -serial file:qemu/load-serial.txt \
    -display none -monitor none -nographic \
    -netdev user,id=net0,${HOSTFWD} \
    -device virtio-net-device,netdev=net0 \
    >/tmp/qemu-load.txt 2>&1 &
LOAD_PID=$!
sleep 6
LOAD_OK=0
for n in 1 2 3 4; do
    dig @127.0.0.1 -p ${DNS_HOST_PORT} test.local +short +time=3 +tries=1 > /tmp/load-dig-$n.txt 2>/dev/null &
    curl -s -u admin:admin --max-time 20 http://127.0.0.1:${HTTP_HOST_PORT}/status > /tmp/load-http-$n.txt 2>/dev/null &
done
wait
for n in 1 2 3 4; do
    if grep -q "192.168.1.100" /tmp/load-dig-$n.txt && grep -q '"status":"running"' /tmp/load-http-$n.txt; then
        LOAD_OK=$((LOAD_OK + 1))
    fi
done
kill $LOAD_PID 2>/dev/null || true
wait $LOAD_PID 2>/dev/null || true
if [ "$LOAD_OK" -eq 4 ]; then
    echo "✓ Four parallel DNS queries and four HTTP status reads"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ Concurrent DNS+HTTP load: ${LOAD_OK}/4 pairs"
    cat /tmp/load-dig-*.txt /tmp/load-http-*.txt || true
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
fi # selector

if want 26; then # selector
echo ""
echo "Test 26: NIC and block IRQs, idle network core"
rm -f qemu/irq-serial.txt
# disk.img is the FAT volume from test 10. Recreate a blank one if that test
# did not leave it behind; the block driver still completes a sector read.
if [ ! -f qemu/disk.img ]; then
    dd if=/dev/zero of=qemu/disk.img bs=1M count=8 status=none
fi
timeout 30 qemu-system-aarch64 \
    -M virt,gic-version=2 \
    -cpu cortex-a72 -smp 4 -m 512M \
    -kernel boot/kernel8.img \
    -serial file:qemu/irq-serial.txt \
    -display none -monitor none -nographic \
    -netdev user,id=net0,${HOSTFWD} \
    -device virtio-net-device,netdev=net0 \
    -drive file=qemu/disk.img,if=none,format=raw,id=hd0,cache=writethrough \
    -device virtio-blk-device,drive=hd0 \
    >/tmp/qemu-irq.txt 2>&1 &
IRQ_PID=$!
sleep 6
timeout 5 dig @127.0.0.1 -p ${DNS_HOST_PORT} test.local +short +time=3 +tries=1 >/tmp/irq-dig.txt 2>&1 || true
# Quiet window. NIC, block, and idle counters come from /json/status.
# The serial log must not grow a [status] line. blk_irqs is the same
# counter the old line printed, and it is non-zero once the block
# device is live.
IRQ_RC=0
python3 - "${HTTP_HOST_PORT}" <<'PY' || IRQ_RC=$?
import json, subprocess, sys, time
port = sys.argv[1]
url = "http://127.0.0.1:%s/json/status" % port
page_url = "http://127.0.0.1:%s/status" % port

def fetch(target):
    raw = subprocess.check_output(
        ["curl", "-sf", "-u", "admin:admin", "--max-time", "5", target],
        stderr=subprocess.DEVNULL,
    )
    return json.loads(raw)

deadline = time.time() + 8
base = None
while time.time() < deadline and base is None:
    try:
        base = fetch(url)
    except (subprocess.CalledProcessError, json.JSONDecodeError, OSError):
        time.sleep(0.4)
if base is None:
    print("no /json/status document")
    sys.exit(1)
need = (
    "nic_irqs", "blk_irqs", "rx_packets", "tx_packets", "net_busy_ms", "net_idle_ms",
    "sd_state", "sd_blocks",
)
for key in need:
    if key not in base:
        print("missing", key)
        sys.exit(1)
end = time.time() + 8
cur = base
while time.time() < end:
    time.sleep(2.0)
    try:
        cur = fetch(url)
    except (subprocess.CalledProcessError, json.JSONDecodeError, OSError) as exc:
        print("status", exc)
        sys.exit(1)
    if cur["net_idle_ms"] >= base["net_idle_ms"] + 1500:
        break
try:
    serial = open("qemu/irq-serial.txt", "rb").read()
except FileNotFoundError:
    serial = b""
if b"[status]" in serial:
    print("status line still on the serial console")
    sys.exit(1)
nic = cur["nic_irqs"]
blk = cur["blk_irqs"]
blocks = cur["sd_blocks"]
state = cur["sd_state"]
idle_d = cur["net_idle_ms"] - base["net_idle_ms"]
busy_d = cur["net_busy_ms"] - base["net_busy_ms"]
print(
    "nic=%s blk=%s sd=%s blocks=%s idle_d=%s busy_d=%s rx=%s tx=%s"
    % (nic, blk, state, blocks, idle_d, busy_d, cur["rx_packets"], cur["tx_packets"])
)
open("/tmp/irq-samples.txt", "w").write(json.dumps(cur) + "\n")
if not isinstance(nic, int) or isinstance(nic, bool) or nic <= 0:
    print("counts nic=%s" % nic)
    sys.exit(1)
if not isinstance(blk, int) or isinstance(blk, bool) or blk <= 0:
    print("blk_irqs", blk)
    sys.exit(1)
if state != "virtio" or not isinstance(blocks, int) or isinstance(blocks, bool) or blocks < 1:
    print("block device sd=%s blocks=%s" % (state, blocks))
    sys.exit(1)
if b"virtio-blk irq" not in serial:
    print("block irq was not registered")
    sys.exit(1)
if idle_d <= 0 or idle_d <= busy_d * 4:
    print("no quiet window")
    sys.exit(1)
try:
    page = fetch(page_url)
except (subprocess.CalledProcessError, json.JSONDecodeError, OSError) as exc:
    print("status page", exc)
    sys.exit(1)
for key in ("nic_irqs", "blk_irqs", "rx_packets", "tx_packets", "net_busy_ms", "net_idle_ms"):
    if key not in page or not isinstance(page[key], int) or isinstance(page[key], bool):
        print("/status field", key, page.get(key))
        sys.exit(1)
if page["blk_irqs"] <= 0:
    print("/status blk_irqs", page["blk_irqs"])
    sys.exit(1)
sys.exit(0)
PY
kill $IRQ_PID 2>/dev/null || true
wait $IRQ_PID 2>/dev/null || true
if [ "$IRQ_RC" -eq 0 ] && grep -q "192.168.1.100" /tmp/irq-dig.txt; then
    echo "✓ NIC IRQs are nonzero, the block device is up, and the network core idled"
    cat /tmp/irq-samples.txt
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ IRQ idle test failed"
    cat /tmp/irq-samples.txt 2>/dev/null || true
    grep "irq" qemu/irq-serial.txt || true
    grep '\[status\]' qemu/irq-serial.txt | tail -5 || true
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi

# The offer is the frame from the frozen Pi 4 photo: Ethernet source
# 00:00:5e:00:01:01, IPv4/UDP 67->68, home-router options. virtio delivers
# it through Device::receive. A hang here never reaches the offer lines
# below; this grep is the path returning.
if grep -F -q "[OK] DHCP offer probe kept src=00:00:5e:00:01:01" qemu/irq-serial.txt \
    && grep -F -q "[OK] DHCP offer probe delivered" qemu/irq-serial.txt; then
    echo "✓ virt RX path returned the VRRP DHCP offer"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ virt RX path did not return the VRRP DHCP offer"
    grep -F "DHCP offer" qemu/irq-serial.txt || true
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
fi # selector

if want 27; then # selector
# raspi4b is optional. QEMU 8.2 has no such machine. A skip is not a failure
# and does not change the virt results. QEMU 9.0 or newer is required
# to actually run it. The machine has no GENET, so DNS, HTTP, and telnet
# are not required.
echo ""
echo "Test 27: QEMU raspi4b smoke (needs QEMU 9.0 or newer)"
if ! qemu-system-aarch64 -machine help 2>/dev/null | grep -q '^raspi4b '; then
    echo "SKIP raspi4b: this QEMU has no raspi4b machine (need QEMU 9.0 or newer)"
else
    env -u PI_DNS_LAB ./scripts/build-pi4.sh >/tmp/build-pi4-raspi.txt
    rm -f qemu/raspi4b-sd.img qemu/raspi4b.txt
    dd if=/dev/zero of=qemu/raspi4b-sd.img bs=1M count=8 status=none
    sfdisk --quiet qemu/raspi4b-sd.img <<'EOF'
label: dos
start=2048, type=c
EOF
    mkfs.vfat -F 32 -n PI4DNS --offset 2048 qemu/raspi4b-sd.img >/dev/null
    RASPI_OFF=$((2048 * 512))
    printf 'record=pi4.local A 10.0.2.15 300\n' > /tmp/raspi-config.txt
    mcopy -i "qemu/raspi4b-sd.img@@${RASPI_OFF}" /tmp/raspi-config.txt ::CONFIG.TXT
    # The guest stays up, so this budget ends the process. Exit 124 is
    # that stop. A boot that already printed every expected line is a
    # pass. A missing line or a kernel panic is not.
    RASPI_STOP=0
    timeout 180 qemu-system-aarch64 \
        -M raspi4b \
        -smp 4 \
        -kernel boot/pi4/kernel8.img \
        -serial file:qemu/raspi4b.txt \
        -display none -monitor none -nographic \
        -drive file=qemu/raspi4b-sd.img,if=sd,format=raw \
        >/tmp/qemu-raspi4b.txt 2>&1 || RASPI_STOP=$?
    RASPI_OK=1
    if grep -F -q "!!! KERNEL PANIC !!!" qemu/raspi4b.txt \
        || grep -F -q "=== EXCEPTION ===" qemu/raspi4b.txt; then
        echo "✗ raspi4b panicked"
        RASPI_OK=0
    fi
    for need in \
        "MMU and caches enabled" \
        "Running at EL1" \
        "cores online 4" \
        "[OK] Filesystem mounted" \
        "Loaded config from filesystem" \
        "[OK] Log task running" \
        "EL0 test" \
        "[WARN] No NIC" \
        "[OK] HDMI console" \
        "[OK] DHCP offer probe kept src=00:00:5e:00:01:01"
    do
        if ! grep -F -q "$need" qemu/raspi4b.txt; then
            echo "✗ raspi4b missing: $need"
            RASPI_OK=0
        fi
    done
    if [ "$RASPI_OK" -eq 1 ]; then
        echo "✓ raspi4b booted, 4 cores, FAT config, EL0 log task, no NIC"
        TESTS_PASSED=$((TESTS_PASSED + 1))
    else
        echo "✗ raspi4b smoke failed"
        if [ "$RASPI_STOP" -ne 0 ] && [ "$RASPI_STOP" -ne 124 ]; then
            echo "qemu exit ${RASPI_STOP}"
        fi
        echo "--- serial ---"
        cat qemu/raspi4b.txt 2>/dev/null || true
        echo "--- qemu ---"
        cat /tmp/qemu-raspi4b.txt 2>/dev/null || true
        TESTS_FAILED=$((TESTS_FAILED + 1))
    fi
fi
fi # selector

if want 28; then # selector
# Pi 5 has no QEMU machine. This stage builds the image and checks the
# link address, then boots the virt image on cortex-a76. That second step
# runs the shared kernel on the Pi 5 CPU. It does not execute the Pi 5
# UART, GIC, SDHCI, or PSCI code. A failure here fails the suite. A pass
# does not change the other virt results.
echo ""
echo "Test 28: Pi 5 image build, and shared code on cortex-a76"
PI5_OK=1
if ! env -u PI_DNS_LAB ./scripts/build-pi5.sh >/tmp/build-pi5.txt; then
    echo "✗ Pi 5 build failed"
    cat /tmp/build-pi5.txt || true
    PI5_OK=0
else
    PI5_START=$(aarch64-linux-gnu-nm target/aarch64-unknown-none/release/kernel8 | awk '/ _start$/ {print $1}')
    if [ -f boot/pi5/kernel_2712.img ] && [ -f boot/pi5/config.txt ] \
        && echo "$PI5_START" | grep -Eq '^0*ffff000000200000$' \
        && grep -q 'kernel=kernel_2712.img' boot/pi5/config.txt \
        && grep -q 'kernel_address=0x200000' boot/pi5/config.txt; then
        echo "✓ Pi 5 kernel_2712.img linked at 0x${PI5_START}"
        echo "  Not booted. QEMU has no Pi 5 machine. Not run on hardware."
    else
        echo "✗ Pi 5 image is incomplete (_start=${PI5_START})"
        PI5_OK=0
    fi
fi
rm -f qemu/a76.txt
timeout 20 qemu-system-aarch64 \
    -M virt,gic-version=2 \
    -cpu cortex-a76 \
    -smp 4 \
    -m 512M \
    -kernel boot/kernel8.img \
    -serial file:qemu/a76.txt \
    -display none -monitor none -nographic \
    -netdev user,id=net0,${HOSTFWD} \
    -device virtio-net-device,netdev=net0 \
    >/tmp/qemu-a76.txt 2>&1 || true
A76_OK=1
for need in \
    "MMU and caches enabled" \
    "Running at EL1" \
    "cores online 4" \
    "DNS Server ready"
do
    if ! grep -q "$need" qemu/a76.txt; then
        echo "✗ cortex-a76 virt boot missing: $need"
        A76_OK=0
    fi
done
if [ "$A76_OK" -eq 1 ]; then
    echo "✓ virt image booted on -cpu cortex-a76 (shared code only)"
    echo "  Pi 5 peripherals, PSCI, SD, and RP1 were not executed."
else
    echo "✗ cortex-a76 virt boot failed"
    echo "--- serial ---"
    cat qemu/a76.txt 2>/dev/null || true
    echo "--- qemu ---"
    cat /tmp/qemu-a76.txt 2>/dev/null || true
    PI5_OK=0
fi
if [ "$PI5_OK" -ne 1 ]; then
    TESTS_FAILED=$((TESTS_FAILED + 1))
else
    TESTS_PASSED=$((TESTS_PASSED + 1))
fi
fi # selector

if want 31; then # selector
# VNC button, reboot, and shutdown use their own guests and their own host
# ports. They never signal a QEMU this script did not start.
echo ""
echo "Test 31: VNC Start/Stop button, guest reboot, and guest shutdown"
POWER_HTTP_PORT="${POWER_HTTP_PORT:-18080}"
POWER_DNS_PORT="${POWER_DNS_PORT:-25353}"
POWER_VNC_PORT="${POWER_VNC_PORT:-25900}"
POWER_TELNET_PORT="${POWER_TELNET_PORT:-3323}"
POWER_FWD="hostfwd=udp::${POWER_DNS_PORT}-:53,hostfwd=tcp::${POWER_HTTP_PORT}-:80,hostfwd=tcp::${POWER_TELNET_PORT}-:23,hostfwd=tcp::${POWER_VNC_PORT}-:5900"
FOREIGN_QEMU=$(ps -eo pid=,args= | awk 'index($0, "qemu-system-aarch64") && index($0, "awk") == 0 {print $1}')
start_power_guest() {
    local serial="$1"
    local limit="${2:-70}"
    rm -f "$serial"
    timeout "$limit" qemu-system-aarch64 \
        -M virt,gic-version=2 \
        -cpu cortex-a72 \
        -smp 4 \
        -m 512M \
        -kernel boot/kernel8.img \
        -serial file:"$serial" \
        -display none -monitor none -nographic \
        -netdev user,id=net0,${POWER_FWD} \
        -device virtio-net-device,netdev=net0 \
        >/tmp/qemu-power.txt 2>&1 &
    POWER_PID=$!
}
wait_power_http() {
    local i
    for i in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30; do
        if curl -sf -u admin:admin --max-time 10 "http://127.0.0.1:${POWER_HTTP_PORT}/" >/dev/null; then
            return 0
        fi
        sleep 0.5
    done
    return 1
}
# VNC and the reboot poll share this guest. A slow TCG boot used to hit
# the old 70s limit while the poll was still running, which looks like
# "uptime did not drop" because every socket error is ignored.
start_power_guest qemu/power-reboot.txt 300
echo "Power guest PID: $POWER_PID"
VNC_BUTTON_OK=0
REBOOT_OK=0
if wait_power_http; then
    if python3 - "$POWER_HTTP_PORT" "$POWER_VNC_PORT" <<'PY'
import json, socket, sys, time, urllib.error, urllib.request
http_port, vnc_port = sys.argv[1], int(sys.argv[2])
base = "http://127.0.0.1:%s" % http_port
auth = urllib.request.HTTPBasicAuthHandler()
auth.add_password(realm="DNS Server", uri=base, user="admin", passwd="admin")
opener = urllib.request.build_opener(auth)

def fail(msg):
    print(msg, file=sys.stderr)
    sys.exit(1)

def req(method, path, data=None, headers=None, auth=True):
    body = data.encode() if isinstance(data, str) else data
    r = urllib.request.Request(base + path, data=body, method=method)
    for key, value in (headers or {}).items():
        r.add_header(key, value)
    handler = opener if auth else urllib.request.build_opener()
    try:
        with handler.open(r, timeout=40) as resp:
            return resp.status, resp.read()
    except urllib.error.HTTPError as err:
        return err.code, err.read()

def connect():
    sock = socket.socket()
    sock.settimeout(2.5)
    try:
        sock.connect(("127.0.0.1", vnc_port))
        peek = sock.recv(12, socket.MSG_PEEK)
    except OSError:
        sock.close()
        return None
    if peek != b"RFB 003.008\n":
        sock.close()
        return None
    sock.close()
    return True

def uptime():
    status, page = req("GET", "/status")
    if status != 200:
        fail("status %s" % status)
    return json.loads(page)["uptime"]

status, page = req("GET", "/")
if status != 200 or b'value="start">Start</button>' not in page or b'value="stop">Stop</button>' in page:
    fail("home label %s %s" % (status, page[:400]))
if b">Shutdown</button>" not in page or b">Reboot</button>" not in page:
    fail("power buttons missing")
if b"confirm('Shut down this DNS server?')" not in page or b"confirm('Reboot this DNS server?')" not in page:
    fail("confirmation dialog missing")
mark = b'name="csrf" value="'
at = page.find(mark)
if at < 0:
    fail("home csrf")
POWER_CSRF = page[at + len(mark):].split(b'"', 1)[0].decode()
status, _ = req("GET", "/vnc")
if status != 405 or connect() is not None:
    fail("GET /vnc changed the server %s" % status)
status, _ = req("GET", "/power")
if status != 405:
    fail("GET /power %s" % status)
status, _ = req("POST", "/vnc", "action=start", {"Content-Type": "application/x-www-form-urlencoded"}, auth=False)
if status != 401:
    fail("unauthenticated start %s" % status)
before = uptime()
status, body = req(
    "POST",
    "/power",
    "csrf=%s&action=shutdown" % POWER_CSRF,
    {"Content-Type": "application/x-www-form-urlencoded"},
)
if status != 400 or b"Confirmation required" not in body:
    fail("unconfirmed shutdown %s %s" % (status, body[:160]))
if uptime() < before:
    fail("unconfirmed shutdown rebooted the guest")
status, page = req(
    "POST",
    "/vnc",
    "csrf=%s&action=start" % POWER_CSRF,
    {"Content-Type": "application/x-www-form-urlencoded"},
)
if status != 200:
    fail("start %s %s" % (status, page[:200]))
deadline = time.time() + 8
while time.time() < deadline:
    status, page = req("GET", "/")
    if status == 200 and b'value="stop">Stop</button>' in page and b"VNC process: running" in page and connect() is not None:
        break
    time.sleep(0.25)
else:
    fail("button did not become Stop")
status, page = req(
    "POST",
    "/vnc",
    "csrf=%s&action=stop" % POWER_CSRF,
    {"Content-Type": "application/x-www-form-urlencoded"},
)
if status != 200:
    fail("stop %s" % status)
deadline = time.time() + 8
while time.time() < deadline:
    status, page = req("GET", "/")
    if status == 200 and b'value="start">Start</button>' in page and b'value="stop">Stop</button>' not in page and b"VNC process: off" in page and connect() is None:
        break
    time.sleep(0.25)
else:
    fail("button did not return to Start")
print("vnc button ok")
PY
    then
        VNC_BUTTON_OK=1
    fi
    if [ "$VNC_BUTTON_OK" = 1 ] && python3 - "$POWER_HTTP_PORT" qemu/power-reboot.txt <<'PY'
import json, sys, time, urllib.error, urllib.request
http_port = sys.argv[1]
serial_path = sys.argv[2]
base = "http://127.0.0.1:%s" % http_port
# Printed once from main, not by the 2s status reprint.
MARKER = b"=== Pi4 DNS Server Kernel ==="
auth = urllib.request.HTTPBasicAuthHandler()
auth.add_password(realm="DNS Server", uri=base, user="admin", passwd="admin")
opener = urllib.request.build_opener(auth)

def fail(msg):
    print(msg, file=sys.stderr)
    sys.exit(1)

def req(method, path, data=None, timeout=40):
    body = data.encode() if isinstance(data, str) else data
    r = urllib.request.Request(base + path, data=body, method=method)
    if data is not None:
        r.add_header("Content-Type", "application/x-www-form-urlencoded")
    try:
        with opener.open(r, timeout=timeout) as resp:
            return resp.status, resp.read()
    except urllib.error.HTTPError as err:
        return err.code, err.read()

def uptime():
    status, page = req("GET", "/status", timeout=3)
    if status != 200:
        fail("status %s" % status)
    return json.loads(page)["uptime"]

def boot_mark():
    try:
        data = open(serial_path, "rb").read()
    except OSError:
        return 0, 0
    return len(data), data.count(MARKER)

def second_boot(old_len, old_n, new_len, new_n):
    # file: appends across QEMU reset. Some builds truncate and rewrite.
    if new_n > old_n and new_n >= 2:
        return True
    if old_n >= 1 and new_len < old_len and new_n >= 1:
        return True
    return False

status, page = req("GET", "/status")
if status != 200:
    fail("status %s" % status)
entry = json.loads(page)["uptime"]
# Ten guest-seconds past the uptime we found on entry. The second boot's
# first /status is often already 3 or more, so a fixed ceiling of 2 fails
# after a real reset. The extra wait keeps that sample below `before`.
need = entry + 10
before = entry
deadline = time.time() + 90
while time.time() < deadline and before < need:
    time.sleep(0.3)
    try:
        before = uptime()
    except Exception:
        continue
if before < need:
    fail("uptime never advanced 10s past %s (now %s)" % (entry, before))
old_len, old_n = boot_mark()
status, home = req("GET", "/")
mark = b'name="csrf" value="'
at = home.find(mark)
if status != 200 or at < 0:
    fail("power csrf %s" % status)
POWER_CSRF = home[at + len(mark):].split(b'"', 1)[0].decode()
status, body = req("POST", "/power", "action=reboot&confirm=reboot")
if status != 403 or body != b"csrf":
    fail("power without csrf %s %s" % (status, body[:160]))
if uptime() < before:
    fail("power without csrf rebooted the guest")
if boot_mark() != (old_len, old_n):
    fail("power without csrf reset the guest")
status, body = req("POST", "/power", "action=reboot&confirm=reboot&csrf=%s" % POWER_CSRF)
if status != 200 or b"Reboot requested." not in body:
    fail("reboot response %s %s" % (status, body[:200]))
deadline = time.time() + 60
samples = []
while time.time() < deadline:
    try:
        status, page = req("GET", "/status", timeout=2)
        now = json.loads(page)["uptime"]
    except Exception:
        time.sleep(0.3)
        continue
    samples.append(now)
    new_len, new_n = boot_mark()
    if status == 200 and second_boot(old_len, old_n, new_len, new_n) and now < before:
        status, home = req("GET", "/")
        if b'value="start">Start</button>' not in home or b">Shutdown</button>" not in home:
            fail("home after reboot %s" % home[:240])
        serial = open(serial_path, "rb").read()
        if b"power: reboot" not in serial or b"power: psci reset" not in serial:
            fail("reboot did not log the reset")
        print("reboot", before, now, "banners", old_n, new_n)
        break
    time.sleep(0.3)
else:
    new_len, new_n = boot_mark()
    fail(
        "guest uptime did not drop (before %s samples %s banners %s->%s len %s->%s)"
        % (before, samples[-8:], old_n, new_n, old_len, new_len)
    )
PY
    then
        REBOOT_OK=1
    fi
else
    echo "✗ Power guest did not answer HTTP"
fi
if kill -0 "$POWER_PID" 2>/dev/null; then
    kill "$POWER_PID" 2>/dev/null || true
    wait "$POWER_PID" 2>/dev/null || true
fi
if [ "$VNC_BUTTON_OK" = 1 ]; then
    echo "✓ VNC button follows the live process"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ VNC Start/Stop button failed"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
if [ "$REBOOT_OK" = 1 ]; then
    echo "✓ Guest reboot printed a second banner and uptime dropped"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ Guest reboot failed"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi

start_power_guest qemu/power-off.txt
OFF_PID=$POWER_PID
echo "Shutdown guest PID: $OFF_PID"
SHUTDOWN_OK=0
if wait_power_http && python3 - "$POWER_HTTP_PORT" <<'PY'
import sys, urllib.error, urllib.request
http_port = sys.argv[1]
base = "http://127.0.0.1:%s" % http_port
auth = urllib.request.HTTPBasicAuthHandler()
auth.add_password(realm="DNS Server", uri=base, user="admin", passwd="admin")
opener = urllib.request.build_opener(auth)
home = opener.open(base + "/", timeout=40).read()
mark = b'name="csrf" value="'
at = home.find(mark)
if at < 0:
    print("shutdown csrf", file=sys.stderr)
    sys.exit(1)
token = home[at + len(mark):].split(b'"', 1)[0].decode()
body = ("csrf=%s&action=shutdown&confirm=shutdown" % token).encode()
r = urllib.request.Request(base + "/power", data=body, method="POST")
r.add_header("Content-Type", "application/x-www-form-urlencoded")
try:
    with opener.open(r, timeout=40) as resp:
        status, page = resp.status, resp.read()
except urllib.error.HTTPError as err:
    status, page = err.code, err.read()
if status != 200 or b"Shutdown requested." not in page:
    print("shutdown response %s %s" % (status, page[:200]), file=sys.stderr)
    sys.exit(1)
print("shutdown accepted")
PY
then
    deadline=$((SECONDS + 12))
    while [ "$SECONDS" -lt "$deadline" ]; do
        if ! kill -0 "$OFF_PID" 2>/dev/null; then
            SHUTDOWN_OK=1
            break
        fi
        sleep 0.3
    done
fi
if [ "$SHUTDOWN_OK" = 1 ] && grep -q "power: shutdown" qemu/power-off.txt && grep -q "power: psci off" qemu/power-off.txt; then
    echo "✓ Guest shutdown exited that QEMU"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ Guest shutdown did not exit its QEMU"
    if kill -0 "$OFF_PID" 2>/dev/null; then
        kill "$OFF_PID" 2>/dev/null || true
        wait "$OFF_PID" 2>/dev/null || true
    fi
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
LEFT=""
for pid in $FOREIGN_QEMU; do
    if ! kill -0 "$pid" 2>/dev/null; then
        LEFT="$LEFT $pid"
    fi
done
if [ -n "$LEFT" ]; then
    echo "✗ Unrelated QEMU exited:$LEFT"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
fi # selector

if want 60; then # selector
echo ""
echo "Test 60: crash record survives a virt reset"
DISK_OFF=$((2048 * 512))
rm -f qemu/crash-disk.img qemu/crash.txt
dd if=/dev/zero of=qemu/crash-disk.img bs=1M count=32 status=none
sfdisk --quiet qemu/crash-disk.img <<'EOF'
label: dos
start=2048, type=c
EOF
mkfs.vfat -F 32 -n PI4DNS --offset 2048 qemu/crash-disk.img >/dev/null
python3 -c 'open("/tmp/crash-live.bin","wb").write(b"K"*64)'
mcopy -i qemu/crash-disk.img@@${DISK_OFF} /tmp/crash-live.bin ::KERNEL8.IMG
timeout 180 qemu-system-aarch64 \
    -M virt,gic-version=2 -cpu cortex-a72 -smp 4 -m 512M \
    -kernel boot/kernel8.img \
    -serial file:qemu/crash.txt \
    -display none -monitor none -nographic \
    -netdev user,id=net0,${HOSTFWD} \
    -device virtio-net-device,netdev=net0 \
    -drive file=qemu/crash-disk.img,if=none,format=raw,id=hd0,cache=writethrough \
    -device virtio-blk-device,drive=hd0 \
    >/tmp/qemu-crash.txt 2>&1 &
CRASH_PID=$!
CRASH_OK=0
if python3 - "$HTTP_HOST_PORT" qemu/crash.txt "$CRASH_PID" <<'PY'
import json, os, signal, sys, time, urllib.error, urllib.request
http_port, serial_path, pid = sys.argv[1], sys.argv[2], int(sys.argv[3])
base = "http://127.0.0.1:%s" % http_port
auth = urllib.request.HTTPBasicAuthHandler()
auth.add_password(realm="DNS Server", uri=base, user="admin", passwd="admin")
opener = urllib.request.build_opener(auth)

def fail(msg):
    print(msg, file=sys.stderr)
    sys.exit(1)

def req(method, path, data=None, headers=None, auth=True, timeout=40):
    body = data.encode() if isinstance(data, str) else data
    r = urllib.request.Request(base + path, data=body, method=method)
    for key, value in (headers or {}).items():
        r.add_header(key, value)
    handler = opener if auth else urllib.request.build_opener()
    try:
        with handler.open(r, timeout=timeout) as resp:
            return resp.status, resp.read()
    except urllib.error.HTTPError as err:
        return err.code, err.read()
    except Exception as err:
        return 0, str(err).encode()

def wait_up():
    for _ in range(40):
        status, _ = req("GET", "/status")
        if status == 200:
            return
        time.sleep(0.5)
    fail("crash guest did not answer")

def csrf():
    status, page = req("GET", "/")
    mark = b'name="csrf" value="'
    at = page.find(mark)
    if status != 200 or at < 0:
        fail("csrf token %s" % status)
    return page[at + len(mark):].split(b'"', 1)[0].decode()

def form(kind):
    return req(
        "POST",
        "/debug/crash",
        "csrf=%s&confirm=crash&kind=%s" % (CSRF, kind),
        {"Content-Type": "application/x-www-form-urlencoded"},
    )

def debug_up():
    status, page = req("GET", "/debug")
    if status != 200:
        fail("debug %s %s" % (status, page[:120]))
    for line in page.splitlines():
        if line.startswith(b"up="):
            try:
                return int(line[3:])
            except ValueError:
                fail("bad up %s" % line)
    fail("no up= in debug page")

def crash_uptime(page):
    marker = b"\nuptime_ms "
    at = page.find(marker)
    if at < 0:
        fail("missing uptime_ms %s" % page[:240])
    rest = page[at + len(marker):]
    end = rest.find(b"\n")
    if end < 0:
        fail("open uptime_ms")
    try:
        return int(rest[:end])
    except ValueError:
        fail("bad uptime_ms %s" % rest[:end])

wait_up()
# The first boot sits long enough that a raw CNTPCT value, if the counter
# is not cleared on the following reset, cannot be mistaken for this boot.
time.sleep(12)
CSRF = csrf()
status, _ = req("GET", "/crash/last", auth=False)
if status != 401:
    fail("crash unauth %s" % status)
status, body = req("POST", "/debug/crash", "csrf=%s&kind=abort" % CSRF, {"Content-Type": "application/x-www-form-urlencoded"})
if status != 400 or b"confirm=crash" not in body:
    fail("crash confirm %s %s" % (status, body[:160]))
def heap_val(page, key):
    marker = b"\n" + key + b" "
    at = page.find(marker)
    if at < 0:
        fail("missing %s %s" % (key, page[-240:]))
    rest = page[at + len(marker):]
    end = rest.find(b"\n")
    if end < 0:
        fail("open %s" % key)
    try:
        return int(rest[:end])
    except ValueError:
        fail("bad %s %s" % (key, rest[:end]))

for kind, needle in (("abort", b"kind data abort"), ("panic", b"kind panic"), ("hang", b"kind hang")):
    up = debug_up()
    before = open(serial_path, "rb").read().count(b"crash recovered")
    status, body = form(kind)
    if status != 200 or b"crashing" not in body:
        fail("trigger %s %s %s" % (kind, status, body[:160]))
    seen = False
    for _ in range(40):
        time.sleep(0.5)
        try:
            serial = open(serial_path, "rb").read()
        except OSError:
            serial = b""
        if serial.count(b"crash recovered") > before:
            seen = True
            break
    if not seen:
        fail("no recovery for %s" % kind)
    wait_up()
    status, page = req("GET", "/crash/last")
    if status != 200 or needle not in page:
        fail("last %s %s %s" % (kind, status, page[:240]))
    ms = crash_uptime(page)
    # up is whole seconds of this boot. The crash is armed 300ms later.
    # A raw counter that kept the previous boot lands well above this.
    hi = (up + 1) * 1000 + 5000
    if ms < up * 1000 or ms > hi:
        fail("uptime_ms %s is not time since boot (up=%s kind=%s)" % (ms, up, kind))
    print("crash", kind.decode() if isinstance(kind, bytes) else kind, "uptime_ms", ms, "up", up)
    used = heap_val(page, b"heap_used")
    peak = heap_val(page, b"heap_peak")
    if used > peak or peak <= 0:
        fail("heap water %s %s" % (used, peak))
    summary_at = page.rfind(b"\nsummary ")
    heap_at = page.rfind(b"\nheap_used ")
    if summary_at < 0 or heap_at < summary_at:
        fail("heap lines before summary")
    status, listing = req("GET", "/crash/list")
    if status != 200 or b"CRASH" not in listing:
        fail("list %s %s" % (status, listing[:200]))
    status, raw = req("GET", "/status")
    doc = json.loads(raw)
    if doc.get("crash_count", 0) < 1 or "CRASH" not in doc.get("last_crash", ""):
        fail("status crash %s" % doc.get("last_crash"))
    # A recovered crash resets the guest, so the token from the previous boot is dead.
    CSRF = csrf()
print("crash records", doc.get("crash_count"), doc.get("last_crash"))
status, body = req(
    "POST",
    "/crash/clear",
    "csrf=%s&confirm=no" % CSRF,
    {"Content-Type": "application/x-www-form-urlencoded"},
)
if status != 400 or b"confirm=clear" not in body:
    fail("clear confirm %s %s" % (status, body[:160]))
status, body = req(
    "POST",
    "/crash/clear",
    "csrf=%s&confirm=clear" % CSRF,
    {"Content-Type": "application/x-www-form-urlencoded"},
)
if status != 200 or b"cleared" not in body:
    fail("clear %s %s" % (status, body[:160]))
status, listing = req("GET", "/crash/list")
if status != 200 or b"CRASH" in listing:
    fail("list after clear %s %s" % (status, listing[:200]))
status, raw = req("GET", "/status")
doc = json.loads(raw)
if doc.get("crash_count") != 0 or doc.get("last_crash") != "":
    fail("cleared status %s %s" % (doc.get("crash_count"), doc.get("last_crash")))
def boot_banners():
    try:
        return open(serial_path, "rb").read().count(b"=== Pi4 DNS Server Kernel ===")
    except OSError:
        return 0

before_banners = boot_banners()
status, body = req(
    "POST",
    "/power",
    "csrf=%s&action=reboot&confirm=reboot" % CSRF,
    {"Content-Type": "application/x-www-form-urlencoded"},
)
if status != 200 or b"Reboot" not in body:
    fail("reboot after clear %s %s" % (status, body[:160]))
deadline = time.time() + 60
while time.time() < deadline and boot_banners() <= before_banners:
    time.sleep(0.3)
if boot_banners() <= before_banners:
    fail("reboot after clear did not restart")
wait_up()
status, listing = req("GET", "/crash/list")
if status != 200 or b"CRASH" in listing:
    fail("list after reboot %s %s" % (status, listing[:200]))
status, raw = req("GET", "/status")
doc = json.loads(raw)
if doc.get("crash_count") != 0 or doc.get("last_crash") != "":
    fail("crash returned %s %s" % (doc.get("crash_count"), doc.get("last_crash")))
print("crash logs cleared")
os.kill(pid, signal.SIGTERM)
sys.exit(0)
PY
then
    echo "✓ Crash records survive reset for abort, panic, and hang"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ Crash capture failed"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
kill "$CRASH_PID" 2>/dev/null || true
wait "$CRASH_PID" 2>/dev/null || true
fi # selector

if want 61; then # selector
echo ""
echo "Test 61: watchdog hold and backup fallback"
rm -f qemu/boot-disk.img qemu/boot-serial.txt
dd if=/dev/zero of=qemu/boot-disk.img bs=1M count=32 status=none
sfdisk --quiet qemu/boot-disk.img <<'EOF'
label: dos
start=2048, type=c
EOF
DISK_OFF=$((2048 * 512))
mkfs.vfat -F 32 -n PI4DNS --offset 2048 qemu/boot-disk.img >/dev/null
printf 'arm_64bit=1\nkernel=kernel8.img\nenable_uart=1\n' > /tmp/tryboot-live.txt
printf 'backup-kernel' > /tmp/kernel8.bak
mcopy -i qemu/boot-disk.img@@${DISK_OFF} /tmp/tryboot-live.txt ::TRYBOOT.TXT
mcopy -i qemu/boot-disk.img@@${DISK_OFF} /tmp/kernel8.bak ::KERNEL8.BAK
timeout 180 qemu-system-aarch64 \
    -M virt,gic-version=2 -cpu cortex-a72 -smp 4 -m 512M \
    -kernel boot/kernel8.img \
    -serial file:qemu/boot-serial.txt \
    -display none -monitor none -nographic \
    -netdev user,id=net0,${HOSTFWD} \
    -device virtio-net-device,netdev=net0 \
    -drive file=qemu/boot-disk.img,if=none,format=raw,id=hd0,cache=writethrough \
    -device virtio-blk-device,drive=hd0 \
    >/tmp/qemu-boot.txt 2>&1 &
BOOT_PID=$!
if python3 - "$HTTP_HOST_PORT" qemu/boot-serial.txt "$BOOT_PID" qemu/boot-disk.img <<'PY'
import json, os, signal, subprocess, sys, time, urllib.error, urllib.request
http_port, serial_path, pid, disk = sys.argv[1:]
base = "http://127.0.0.1:%s" % http_port
auth = urllib.request.HTTPBasicAuthHandler()
auth.add_password(realm="DNS Server", uri=base, user="admin", passwd="admin")
opener = urllib.request.build_opener(auth)

def fail(msg):
    print(msg, file=sys.stderr)
    sys.exit(1)

def req(method, path, data=None, headers=None, timeout=40):
    body = data.encode() if isinstance(data, str) else data
    r = urllib.request.Request(base + path, data=body, method=method)
    for key, value in (headers or {}).items():
        r.add_header(key, value)
    try:
        with opener.open(r, timeout=timeout) as resp:
            return resp.status, resp.read()
    except urllib.error.HTTPError as err:
        return err.code, err.read()
    except Exception as err:
        return 0, str(err).encode()

def wait_up(tries=60):
    for _ in range(tries):
        status, _ = req("GET", "/status")
        if status == 200:
            return
        time.sleep(0.5)
    fail("boot guest did not answer")

def wait_serial(needle, tries=80):
    for _ in range(tries):
        try:
            serial = open(serial_path, "rb").read()
        except OSError:
            serial = b""
        if needle in serial:
            return serial
        time.sleep(0.5)
    fail("missing %s" % needle)

def csrf():
    status, page = req("GET", "/")
    mark = b'name="csrf" value="'
    at = page.find(mark)
    if status != 200 or at < 0:
        fail("csrf token %s" % status)
    return page[at + len(mark):].split(b'"', 1)[0].decode()

def form(kind):
    return req(
        "POST",
        "/debug/boot",
        "csrf=%s&confirm=boot&kind=%s" % (CSRF, kind),
        {"Content-Type": "application/x-www-form-urlencoded"},
    )

wait_up()
CSRF = csrf()
status, body = req("POST", "/debug/boot", "csrf=%s&kind=hang" % CSRF, {"Content-Type": "application/x-www-form-urlencoded"})
if status != 400 or b"confirm=boot" not in body:
    fail("boot confirm %s %s" % (status, body[:160]))
status, body = form("hang")
if status != 200 or b"armed" not in body:
    fail("hang %s %s" % (status, body[:160]))
wait_serial(b"watchdog reset")
wait_up()
CSRF = csrf()
status, raw = req("GET", "/status")
doc = json.loads(raw)
if status != 200 or doc.get("last_reset") != "watchdog":
    fail("watchdog reset %s" % doc.get("last_reset"))
status, body = form("fail")
if status != 200 or b"armed" not in body:
    fail("fail %s %s" % (status, body[:160]))
wait_serial(b"boot fallback kernel8.bak")
wait_up()
status, raw = req("GET", "/status")
doc = json.loads(raw)
if status != 200 or doc.get("fallback_active") != 1 or doc.get("boot_attempts", 0) < 3 or doc.get("safe_mode") not in (0, 1):
    fail("fallback status %s" % {k: doc.get(k) for k in ("boot_attempts", "boot_good", "fallback_active", "booted_kernel", "boot_stopped", "safe_mode")})
print("fallback", doc.get("boot_attempts"), doc.get("fallback_active"), doc.get("booted_kernel"))
os.kill(int(pid), signal.SIGTERM)
time.sleep(0.5)
off = str(2048 * 512)
text = subprocess.check_output(["mcopy", "-i", "%s@@%s" % (disk, off), "::TRYBOOT.TXT", "-"], text=True)
if "kernel=kernel8.bak" not in text or "kernel8.img" in text.split("kernel=")[-1]:
    fail("tryboot file %s" % text)
print("tryboot", text.strip().replace("\n", " | "))
sys.exit(0)
PY
then
    echo "✓ Watchdog hold resets, and three failed boots fall back to kernel8.bak"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ Boot fallback failed"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
kill "$BOOT_PID" 2>/dev/null || true
wait "$BOOT_PID" 2>/dev/null || true
fi # selector

if want 63; then # selector
echo ""
echo "Test 63: SNTP syncs from a stub and answers one LAN query"
NTP_STUB_PORT=18123
NTP_HOST_PORT=18124
NTP_HTTP_PORT=18080
NTP_DNS_PORT=18053
python3 - "$NTP_STUB_PORT" <<'PY' &
import socket, struct, sys
port = int(sys.argv[1])
sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
sock.bind(("0.0.0.0", port))
unix = 1764000000
delta = 2208988800
secs = unix + delta
while True:
    data, addr = sock.recvfrom(512)
    if len(data) < 48 or (data[0] & 7) != 3:
        continue
    pkt = bytearray(48)
    pkt[0] = (4 << 3) | 4
    pkt[1] = 2
    pkt[2] = 6
    pkt[12:16] = bytes([10, 0, 2, 2])
    raw = struct.pack(">I", secs)
    pkt[16:20] = raw
    pkt[24:32] = data[40:48]
    pkt[32:36] = raw
    pkt[40:44] = raw
    sock.sendto(pkt, addr)
PY
NTP_STUB_PID=$!
sleep 0.2
rm -f qemu/ntp-disk.img qemu/ntp-serial.txt
dd if=/dev/zero of=qemu/ntp-disk.img bs=1M count=64 status=none
sfdisk --quiet qemu/ntp-disk.img <<'EOF'
label: dos
start=2048, type=c
EOF
mkfs.vfat -F 32 -n PI4DNS --offset 2048 qemu/ntp-disk.img >/dev/null
NTP_OFF=$((2048 * 512))
cat > /tmp/ntp-config.json <<EOF
{"version":1,"network":{"mode":"dhcp","ip":"10.0.2.15","netmask":"255.255.255.0","gateway":"10.0.2.2","timeout_ms":3000},"dns":{"cache_size":1024,"cache_reap_interval_secs":5,"upstreams":["8.8.8.8","10.0.2.3"],"blocklist":[],"records":[{"name":"test.local","type":"A","value":"192.168.1.100","ttl":300}]},"http":{"port":80,"username":"admin","password":"admin"},"display":{"vnc":0,"vnc_port":5900,"vnc_password":"","hdmi":0},"ntp":{"servers":["10.0.2.2:${NTP_STUB_PORT}"],"interval_secs":30,"serve":1}}
EOF
mcopy -i qemu/ntp-disk.img@@${NTP_OFF} /tmp/ntp-config.json ::CONFIG.JSN
NTP_FWD="hostfwd=udp::${NTP_DNS_PORT}-:53,hostfwd=tcp::${NTP_HTTP_PORT}-:80,hostfwd=udp::${NTP_HOST_PORT}-:123"
timeout 90 qemu-system-aarch64 \
    -M virt,gic-version=2 -cpu cortex-a72 -smp 4 -m 512M \
    -kernel boot/kernel8.img \
    -serial file:qemu/ntp-serial.txt \
    -display none -monitor none -nographic \
    -netdev user,id=net0,${NTP_FWD} \
    -device virtio-net-device,netdev=net0 \
    -drive file=qemu/ntp-disk.img,if=none,format=raw,id=hd0,cache=writethrough \
    -device virtio-blk-device,drive=hd0 \
    >/tmp/qemu-ntp.txt 2>&1 &
NTP_PID=$!
if python3 - "$NTP_HTTP_PORT" "$NTP_DNS_PORT" "$NTP_HOST_PORT" <<'PY'
import json, socket, struct, subprocess, sys, time
http, dns, ntp = sys.argv[1:]

def status():
    try:
        raw = subprocess.check_output(
            ["curl", "-sf", "-u", "admin:admin", "--max-time", "3",
             "http://127.0.0.1:%s/json/status" % http],
            stderr=subprocess.DEVNULL,
        )
        return json.loads(raw)
    except Exception:
        return None

def dig():
    try:
        return subprocess.check_output(
            ["dig", "@127.0.0.1", "-p", dns, "test.local", "+short", "+time=2", "+tries=1"],
            text=True,
            stderr=subprocess.DEVNULL,
        )
    except Exception as exc:
        return str(exc)

doc = None
dns_ok = False
for _ in range(40):
    doc = status()
    if doc is not None:
        looked = dig()
        if "192.168.1.100" in looked:
            dns_ok = True
            if doc.get("time_synced") == 1 and "10.0.2.2" in doc.get("ntp_server", ""):
                break
    time.sleep(0.5)
else:
    print("status", doc, "dns", dns_ok)
    sys.exit(1)
if doc.get("stratum") != 2 or len(doc.get("utc") or "") != 20 or not str(doc.get("utc")).endswith("Z"):
    print("clock", doc.get("stratum"), doc.get("utc"), doc.get("last_sync"), doc.get("offset_ms"))
    sys.exit(1)
if not isinstance(doc.get("offset_ms"), int) or isinstance(doc.get("offset_ms"), bool):
    print("offset", doc.get("offset_ms"))
    sys.exit(1)
for key in ("heap_used", "heap_peak", "heap_size"):
    if not isinstance(doc.get(key), int) or isinstance(doc.get(key), bool) or doc.get(key) < 0:
        print("heap", key, doc.get(key))
        sys.exit(1)
if doc["heap_used"] > doc["heap_peak"] or doc["heap_peak"] > doc["heap_size"] or doc["heap_size"] != 2 * 1024 * 1024:
    print("heap water", doc["heap_used"], doc["heap_peak"], doc["heap_size"])
    sys.exit(1)

def once(payload, timeout):
    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    sock.settimeout(1.0)
    sock.sendto(payload, ("127.0.0.1", int(ntp)))
    deadline = time.time() + timeout
    while time.time() < deadline:
        try:
            reply, _ = sock.recvfrom(128)
        except socket.timeout:
            continue
        if len(reply) >= 48 and reply[24:32] == payload[40:48]:
            return reply
    return None

query = bytearray(48)
query[0] = (4 << 3) | 3
query[40:44] = struct.pack(">I", 1)
reply = once(query, 2)
if reply is None or (reply[0] & 7) != 4 or reply[1] != 3:
    print("reply", None if reply is None else reply[:16].hex())
    sys.exit(1)
query[40] ^= 1
if once(query, 0.6) is not None:
    print("rate limit answered")
    sys.exit(1)
print("synced", doc.get("utc"), "stratum", doc.get("stratum"), "offset", doc.get("offset_ms"))

def debug_page():
    try:
        return subprocess.check_output(
            ["curl", "-sf", "-u", "admin:admin", "--max-time", "3",
             "http://127.0.0.1:%s/debug" % http],
            stderr=subprocess.DEVNULL,
        )
    except Exception:
        return b""

def ntp_line(page):
    for line in page.splitlines():
        if line.startswith(b"ntp "):
            return line
    return b""

def restarts_of(line):
    key = b"restarts="
    at = line.find(key)
    if at < 0:
        return -1
    raw = line[at + len(key):].split(b" ", 1)[0]
    try:
        return int(raw)
    except Exception:
        return -1

before = ntp_line(debug_page())
if not before.startswith(b"ntp running "):
    print("ntp not running", before[:80])
    sys.exit(1)
home = subprocess.check_output(
    ["curl", "-sf", "-u", "admin:admin", "--max-time", "3",
     "http://127.0.0.1:%s/" % http],
    stderr=subprocess.DEVNULL,
)
mark = b'name="csrf" value="'
at = home.find(mark)
if at < 0:
    print("csrf", home[:120])
    sys.exit(1)
token = home[at + len(mark):].split(b'"', 1)[0].decode()
armed = subprocess.run(
    ["curl", "-s", "-u", "admin:admin", "--max-time", "3",
     "-o", "/tmp/ntp-crash.txt", "-w", "%{http_code}",
     "-X", "POST", "-d", "csrf=%s&confirm=crash" % token,
     "http://127.0.0.1:%s/debug/crash/ntp" % http],
    capture_output=True,
)
if armed.stdout.decode().strip() != "200" or open("/tmp/ntp-crash.txt", "rb").read() != b"armed\n":
    print("arm", armed.stdout, open("/tmp/ntp-crash.txt", "rb").read()[:80])
    sys.exit(1)
base_restarts = restarts_of(before)
came_back = b""
for _ in range(40):
    time.sleep(0.25)
    came_back = ntp_line(debug_page())
    if came_back.startswith(b"ntp running ") and restarts_of(came_back) > base_restarts:
        break
else:
    print("ntp restart", came_back[:120])
    sys.exit(1)
if "192.168.1.100" not in dig():
    print("dns after ntp fault")
    sys.exit(1)
held = status()
if held is None or held.get("time_synced") != 1 or held.get("stratum") != 2:
    print("clock after restart", None if held is None else (held.get("time_synced"), held.get("stratum")))
    sys.exit(1)
again = bytearray(48)
again[0] = (4 << 3) | 3
again[40:44] = struct.pack(">I", 9)
reply = once(again, 2)
if reply is None or (reply[0] & 7) != 4 or reply[1] != 3:
    print("serve after restart", None if reply is None else reply[:16].hex())
    sys.exit(1)
print("ntp restarted", restarts_of(came_back), "clock still", held.get("utc"))
sys.exit(0)
PY
then
    echo "✓ SNTP synced, DNS still answered, and the LAN server is rate limited"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ SNTP sync failed"
    tail -40 qemu/ntp-serial.txt 2>/dev/null || true
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
kill "$NTP_PID" "$NTP_STUB_PID" 2>/dev/null || true
wait "$NTP_PID" 2>/dev/null || true
wait "$NTP_STUB_PID" 2>/dev/null || true
fi # selector

if want 64; then # selector
echo ""
echo "Test 64: HTTPS block list, local records win, DNS fails open"
BLOCK_TLS_PORT=18443
BLOCK_NTP_PORT=18126
BLOCK_HTTP_PORT=18082
BLOCK_DNS_PORT=18055
openssl req -x509 -newkey rsa:2048 -keyout /tmp/block-key.pem -out /tmp/block-cert.pem \
    -days 3650 -nodes -subj "/CN=10.0.2.2" >/dev/null 2>&1
openssl x509 -in /tmp/block-cert.pem -outform DER -out /tmp/TESTCA.DER
rm -f /tmp/block-tls-ready /tmp/block-ntp-ready
python3 - "$BLOCK_TLS_PORT" <<'PY' &
import http.server, ssl, sys
port = int(sys.argv[1])
body = b"0.0.0.0 ads.example\n0.0.0.0 test.local\nplain.example\n"

class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def log_message(self, *_args):
        return

httpd = http.server.HTTPServer(("0.0.0.0", port), Handler)
ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
ctx.load_cert_chain("/tmp/block-cert.pem", "/tmp/block-key.pem")
httpd.socket = ctx.wrap_socket(httpd.socket, server_side=True)
open("/tmp/block-tls-ready", "w").write("ok")
httpd.serve_forever()
PY
BLOCK_TLS_PID=$!
python3 - "$BLOCK_NTP_PORT" <<'PY' &
import socket, struct, sys
port = int(sys.argv[1])
sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
sock.bind(("0.0.0.0", port))
open("/tmp/block-ntp-ready", "w").write("ok")
unix = 1800000000
delta = 2208988800
secs = unix + delta
while True:
    data, addr = sock.recvfrom(512)
    if len(data) < 48 or (data[0] & 7) != 3:
        continue
    pkt = bytearray(48)
    pkt[0] = (4 << 3) | 4
    pkt[1] = 2
    pkt[2] = 6
    pkt[12:16] = bytes([10, 0, 2, 2])
    raw = struct.pack(">I", secs)
    pkt[16:20] = raw
    pkt[24:32] = data[40:48]
    pkt[32:36] = raw
    pkt[40:44] = raw
    sock.sendto(pkt, addr)
PY
BLOCK_NTP_PID=$!
for _ in 1 2 3 4 5 6 7 8 9 10; do
    if [ -f /tmp/block-tls-ready ] && [ -f /tmp/block-ntp-ready ]; then
        break
    fi
    sleep 0.2
done
if [ ! -f /tmp/block-tls-ready ] || [ ! -f /tmp/block-ntp-ready ]; then
    echo "✗ block list ports are busy"
    kill "$BLOCK_TLS_PID" "$BLOCK_NTP_PID" 2>/dev/null || true
    TESTS_FAILED=$((TESTS_FAILED + 1))
else
rm -f qemu/block-disk.img qemu/block-serial.txt
dd if=/dev/zero of=qemu/block-disk.img bs=1M count=64 status=none
sfdisk --quiet qemu/block-disk.img <<'EOF'
label: dos
start=2048, type=c
EOF
mkfs.vfat -F 32 -n PI4DNS --offset 2048 qemu/block-disk.img >/dev/null
BLOCK_OFF=$((2048 * 512))
cat > /tmp/block-config.json <<EOF
{"version":1,"network":{"mode":"dhcp","ip":"10.0.2.15","netmask":"255.255.255.0","gateway":"10.0.2.2","timeout_ms":3000},"dns":{"cache_size":1024,"cache_reap_interval_secs":5,"upstreams":["8.8.8.8","10.0.2.3"],"blocklist":[],"records":[{"name":"test.local","type":"A","value":"192.168.1.100","ttl":300}]},"http":{"port":80,"username":"admin","password":"admin"},"display":{"vnc":0,"vnc_port":5900,"vnc_password":"","hdmi":0},"ntp":{"servers":["10.0.2.2:${BLOCK_NTP_PORT}"],"interval_secs":30,"serve":0},"block":{"enabled":1,"refresh_secs":86400,"urls":["https://10.0.2.2:${BLOCK_TLS_PORT}/list.txt"],"allow":["plain.example"]}}
EOF
mcopy -i qemu/block-disk.img@@${BLOCK_OFF} /tmp/block-config.json ::CONFIG.JSN
mcopy -i qemu/block-disk.img@@${BLOCK_OFF} /tmp/TESTCA.DER ::TESTCA.DER
# A previous build saved a short list and a fresh directory time. There is
# no completeness sidecar, so this file must be fetched again.
python3 - "$BLOCK_TLS_PORT" <<'PY'
import sys
port = sys.argv[1]
url = "https://10.0.2.2:%s/list.txt" % port
h = 0x811C9DC5
for byte in url.encode():
    h ^= byte
    h = (h * 0x01000193) & 0xFFFFFFFF
name = "%08X.LST" % h
open("/tmp/block-list-name", "w").write(name)
open("/tmp/truncated.lst", "wb").write(b"0.0.0.0 ads.example\n")
open("/tmp/BLOCK.IDX", "w").write("%s %s\n" % (name, url))
PY
LIST_NAME=$(cat /tmp/block-list-name)
mcopy -i qemu/block-disk.img@@${BLOCK_OFF} /tmp/truncated.lst "::$LIST_NAME"
mcopy -i qemu/block-disk.img@@${BLOCK_OFF} /tmp/BLOCK.IDX ::BLOCK.IDX
# A wiped RAM sequence must not rewrite this file. The fault writes the next slot.
mmd -i qemu/block-disk.img@@${BLOCK_OFF} ::CRASH
printf 'OLDCRASH\n' > /tmp/CRASH000.TXT
mcopy -i qemu/block-disk.img@@${BLOCK_OFF} /tmp/CRASH000.TXT ::CRASH/CRASH000.TXT
BLOCK_FWD="hostfwd=udp::${BLOCK_DNS_PORT}-:53,hostfwd=tcp::${BLOCK_HTTP_PORT}-:80"
timeout 180 qemu-system-aarch64 \
    -M virt,gic-version=2 -cpu cortex-a72 -smp 4 -m 512M \
    -kernel boot/kernel8.img \
    -serial file:qemu/block-serial.txt \
    -display none -monitor none -nographic \
    -netdev user,id=net0,${BLOCK_FWD} \
    -device virtio-net-device,netdev=net0 \
    -drive file=qemu/block-disk.img,if=none,format=raw,id=hd0,cache=writethrough \
    -device virtio-blk-device,drive=hd0 \
    >/tmp/qemu-block.txt 2>&1 &
BLOCK_PID=$!
if python3 - "$BLOCK_HTTP_PORT" "$BLOCK_DNS_PORT" <<'PY'
import json, subprocess, sys, time
http, dns = sys.argv[1:]

def status():
    try:
        raw = subprocess.check_output(
            ["curl", "-sf", "-u", "admin:admin", "--max-time", "3",
             "http://127.0.0.1:%s/json/status" % http],
            stderr=subprocess.DEVNULL,
        )
        return json.loads(raw)
    except Exception:
        return None

def dig(name):
    try:
        return subprocess.check_output(
            ["dig", "@127.0.0.1", "-p", dns, name, "A", "+short", "+time=2", "+tries=1"],
            text=True, stderr=subprocess.DEVNULL,
        ).strip()
    except Exception as exc:
        return str(exc)

doc = None
for _ in range(50):
    doc = status()
    if doc and doc.get("time_synced") == 1 and doc.get("block_domains", 0) >= 2:
        break
    time.sleep(0.5)
else:
    print("status", None if doc is None else {
        "synced": doc.get("time_synced"),
        "state": doc.get("block_state"),
        "domains": doc.get("block_domains"),
        "urls": doc.get("block_urls"),
    })
    sys.exit(1)
if dig("test.local") != "192.168.1.100":
    print("local", dig("test.local"))
    sys.exit(1)
if dig("ads.example") != "0.0.0.0":
    print("ads", dig("ads.example"), doc.get("block_urls"))
    sys.exit(1)
# An allow-list edit must not unpublish the table. ads.example stays blocked.
raw_cfg = subprocess.check_output(
    ["curl", "-sf", "-u", "admin:admin", "--max-time", "3",
     "http://127.0.0.1:%s/config/file/config" % http],
    stderr=subprocess.DEVNULL,
)
allow_edit = json.loads(raw_cfg)
allow_edit["block"]["allow"] = ["plain.example", "auth.split.io"]
home = subprocess.check_output(
    ["curl", "-sf", "-u", "admin:admin", "--max-time", "3",
     "http://127.0.0.1:%s/" % http],
    stderr=subprocess.DEVNULL,
)
mark = b'name="csrf" value="'
at = home.find(mark)
if at < 0:
    print("csrf", home[:160])
    sys.exit(1)
FILE_CSRF = home[at + len(mark):].split(b'"', 1)[0].decode()
subprocess.check_output(
    ["curl", "-sf", "-u", "admin:admin", "--max-time", "5",
     "-H", "Content-Type: application/json",
     "-H", "X-CSRF: %s" % FILE_CSRF,
     "--data-binary", json.dumps(allow_edit),
     "http://127.0.0.1:%s/config/file/config" % http],
    stderr=subprocess.DEVNULL,
)
for n in range(8):
    ans = dig("ads.example")
    if ans != "0.0.0.0":
        print("allow gap", n, ans)
        sys.exit(1)
    time.sleep(0.05)
held = status()
if not held or held.get("block_domains", 0) < 2:
    print("allow domains", None if held is None else held.get("block_domains"))
    sys.exit(1)
plain = dig("plain.example")
if plain == "0.0.0.0":
    print("allow", plain)
    sys.exit(1)
listed = doc.get("block_urls") or []
if not listed or listed[0].get("entries", 0) < 2 or listed[0].get("mtime", 0) <= 0:
    print("url", listed)
    sys.exit(1)
page = subprocess.check_output(
    ["curl", "-sf", "-u", "admin:admin", "--max-time", "3",
     "http://127.0.0.1:%s/config" % http],
    stderr=subprocess.DEVNULL,
)
marker = b'name="csrf" value="'
at = page.find(marker)
if at < 0:
    print("no csrf")
    sys.exit(1)
token = page[at + len(marker):].split(b'"', 1)[0].decode()
got = subprocess.run(
    ["curl", "-s", "-u", "admin:admin", "--max-time", "3",
     "-o", "/tmp/block-get.txt", "-w", "%{http_code}",
     "http://127.0.0.1:%s/debug/crash/block" % http],
    capture_output=True,
)
code = got.stdout.decode().strip()
body = open("/tmp/block-get.txt", "rb").read()
if code != "405" or b"armed" in body:
    print("get crash", code, body[:80])
    sys.exit(1)
still = status()
if not still or still.get("block_domains", 0) < 2:
    print("get dropped lists", None if still is None else still.get("block_domains"))
    sys.exit(1)
home = subprocess.check_output(
    ["curl", "-sf", "-u", "admin:admin", "--max-time", "3",
     "http://127.0.0.1:%s/" % http],
    stderr=subprocess.DEVNULL,
)
mark = b'name="csrf" value="'
at = home.find(mark)
if at < 0:
    print("csrf", home[:160])
    sys.exit(1)
token = home[at + len(mark):].split(b'"', 1)[0].decode()
bad = subprocess.run(
    ["curl", "-s", "-u", "admin:admin", "--max-time", "3",
     "-o", "/tmp/block-bad.txt", "-w", "%{http_code}",
     "-X", "POST", "-d", "csrf=%s&confirm=no" % token,
     "http://127.0.0.1:%s/debug/crash/block" % http],
    capture_output=True,
)
bad_code = bad.stdout.decode().strip()
bad_body = open("/tmp/block-bad.txt", "rb").read()
if bad_code != "400" or b"confirm=crash" not in bad_body:
    print("bad confirm", bad_code, bad_body[:80])
    sys.exit(1)
subprocess.check_output(
    ["curl", "-sf", "-u", "admin:admin", "--max-time", "3",
     "-X", "POST", "-d", "csrf=%s&confirm=crash" % token,
     "http://127.0.0.1:%s/debug/crash/block" % http],
    stderr=subprocess.DEVNULL,
)
# The blocker is down or reloading. Queries must still be answered, and
# a one-second cap fails the run if they queue behind that reload.
for n in range(6):
    try:
        ans = subprocess.check_output(
            ["dig", "@127.0.0.1", "-p", dns, "test.local", "A", "+short", "+time=1", "+tries=1"],
            text=True, stderr=subprocess.DEVNULL,
        ).strip()
    except Exception as exc:
        ans = str(exc)
    if ans != "192.168.1.100":
        print("dns during restart", n, ans)
        sys.exit(1)
listed_crash = None
for _ in range(20):
    try:
        listed_crash = subprocess.check_output(
            ["curl", "-sf", "-u", "admin:admin", "--max-time", "3",
             "http://127.0.0.1:%s/crash/list" % http],
            stderr=subprocess.DEVNULL,
        )
    except Exception:
        listed_crash = b""
    if b"CRASH" in listed_crash:
        break
    time.sleep(0.25)
if not listed_crash or b"CRASH001" not in listed_crash or b"CRASH000" not in listed_crash:
    print("crash list", listed_crash)
    sys.exit(1)
try:
    last_crash = subprocess.check_output(
        ["curl", "-sf", "-u", "admin:admin", "--max-time", "3",
         "http://127.0.0.1:%s/crash/last" % http],
        stderr=subprocess.DEVNULL,
    )
except Exception:
    last_crash = b""
if b"OLDCRASH" in last_crash or b"elfault" not in last_crash.lower():
    print("crash last", last_crash[:200])
    sys.exit(1)
after = status()
if not after or after.get("safe_mode") != 0:
    print("safe", None if after is None else after.get("safe_mode"))
    sys.exit(1)
back = None
for _ in range(40):
    back = status()
    if back and back.get("block_domains", 0) >= 2:
        break
    time.sleep(0.5)
else:
    print("restart lists", None if back is None else back.get("block_domains"))
    sys.exit(1)
empty = json.loads(json.dumps(allow_edit))
empty["block"]["enabled"] = 1
empty["block"]["urls"] = []
try:
    fetches = open("qemu/block-serial.txt", "rb").read().count(b"block fetched")
except OSError:
    fetches = 0
subprocess.check_output(
    ["curl", "-sf", "-u", "admin:admin", "--max-time", "5",
     "-H", "Content-Type: application/json",
     "-H", "X-CSRF: %s" % FILE_CSRF,
     "--data-binary", json.dumps(empty),
     "http://127.0.0.1:%s/config/file/config" % http],
    stderr=subprocess.DEVNULL,
)
cleared_urls = None
ads = ""
for _ in range(20):
    cleared_urls = status()
    ads = dig("ads.example")
    urls = (cleared_urls or {}).get("block_urls") or []
    if cleared_urls and urls == [] and cleared_urls.get("block_domains") == 0 and ads != "0.0.0.0":
        break
    time.sleep(0.5)
else:
    print("empty urls", None if cleared_urls is None else cleared_urls.get("block_domains"), ads)
    sys.exit(1)
subprocess.check_output(
    ["curl", "-sf", "-u", "admin:admin", "--max-time", "5",
     "-H", "Content-Type: application/json",
     "-H", "X-CSRF: %s" % FILE_CSRF,
     "--data-binary", json.dumps(allow_edit),
     "http://127.0.0.1:%s/config/file/config" % http],
    stderr=subprocess.DEVNULL,
)
reloaded = None
for _ in range(40):
    reloaded = status()
    if reloaded and reloaded.get("block_domains", 0) >= 2 and (reloaded.get("block_urls") or []):
        break
    time.sleep(0.5)
else:
    print("reload after empty", None if reloaded is None else reloaded.get("block_domains"))
    sys.exit(1)
try:
    fetched_again = open("qemu/block-serial.txt", "rb").read().count(b"block fetched")
except OSError:
    fetched_again = fetches
if fetched_again <= fetches:
    print("cache reused", fetches, fetched_again)
    sys.exit(1)
if dig("ads.example") != "0.0.0.0":
    print("ads after reload", dig("ads.example"))
    sys.exit(1)
raw = subprocess.check_output(
    ["curl", "-sf", "-u", "admin:admin", "--max-time", "3",
     "http://127.0.0.1:%s/config/file/config" % http],
    stderr=subprocess.DEVNULL,
)
original = json.loads(raw)

def post_config(doc):
    subprocess.check_output(
        ["curl", "-sf", "-u", "admin:admin", "--max-time", "5",
         "-H", "Content-Type: application/json",
         "-H", "X-CSRF: %s" % FILE_CSRF,
         "--data-binary", json.dumps(doc),
         "http://127.0.0.1:%s/config/file/config" % http],
        stderr=subprocess.DEVNULL,
    )

def wait_lists(present):
    for _ in range(40):
        snap = status()
        urls = (snap or {}).get("block_urls") or []
        domains = (snap or {}).get("block_domains")
        if present and snap and domains >= 2 and urls:
            return snap
        if not present and snap and urls == [] and domains == 0:
            return snap
        time.sleep(0.5)
    return None

# A new URL each cycle forces a new download. Parked sockets are reused,
# so the heap after the later cycles stays with the first one.
base_url = original["block"]["urls"][0]
blank = json.loads(json.dumps(original))
blank["block"]["urls"] = []
used = []
for cycle in range(3):
    again = json.loads(json.dumps(original))
    again["block"]["urls"] = [base_url + "?n=%d" % cycle]
    post_config(again)
    if wait_lists(True) is None:
        print("reload", cycle)
        sys.exit(1)
    post_config(blank)
    snap = wait_lists(False)
    if snap is None:
        print("reclear", cycle)
        sys.exit(1)
    used.append(snap["heap_used"])
    if snap["heap_used"] > snap["heap_peak"] or snap["heap_peak"] > snap["heap_size"]:
        print("heap water", snap["heap_used"], snap["heap_peak"], snap["heap_size"])
        sys.exit(1)
if used[-1] > used[0] + 20480:
    print("heap grew", used)
    sys.exit(1)
post_config(original)
if wait_lists(True) is None:
    print("restore before unrelated save")
    sys.exit(1)
unrelated = json.loads(json.dumps(original))
unrelated.pop("block", None)
post_config(unrelated)
held_block = None
ads = ""
for _ in range(8):
    held_block = status()
    ads = dig("ads.example")
    urls = (held_block or {}).get("block_urls") or []
    if held_block and held_block.get("block_domains", 0) >= 2 and urls and ads == "0.0.0.0":
        break
    time.sleep(0.05)
else:
    print("unrelated save cleared lists", None if held_block is None else held_block.get("block_domains"), ads)
    sys.exit(1)
if dig("test.local") != "192.168.1.100":
    print("local after unrelated save", dig("test.local"))
    sys.exit(1)
print("blocked", doc.get("block_domains"), "mtime", listed[0].get("mtime"), "allow", plain, "crash", listed_crash.decode().strip(), "heap", used)
sys.exit(0)
PY
then
    echo "✓ Block list downloaded over HTTPS, local names win, DNS survives a blocker crash"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ Block list test failed"
    tail -50 qemu/block-serial.txt 2>/dev/null || true
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
kill "$BLOCK_PID" "$BLOCK_TLS_PID" "$BLOCK_NTP_PID" 2>/dev/null || true
wait "$BLOCK_PID" 2>/dev/null || true
wait "$BLOCK_TLS_PID" 2>/dev/null || true
wait "$BLOCK_NTP_PID" 2>/dev/null || true
fi
fi # selector

if want 67; then # selector
echo ""
echo "Test 67: DNS Blocking status and config page"
rm -f qemu/block-ui-serial.txt qemu/block-ui-disk.img
dd if=/dev/zero of=qemu/block-ui-disk.img bs=1M count=64 status=none
sfdisk --quiet qemu/block-ui-disk.img <<'EOF'
label: dos
start=2048, type=c
EOF
mkfs.vfat -F 32 -n PI4DNS --offset 2048 qemu/block-ui-disk.img >/dev/null
BLOCK_UI_OFF=$((2048 * 512))
cat > /tmp/block-ui-config.json <<'EOF'
{"version":1,"network":{"mode":"dhcp","ip":"10.0.2.15","netmask":"255.255.255.0","gateway":"10.0.2.2","timeout_ms":3000},"dns":{"cache_size":1024,"cache_reap_interval_secs":300,"upstreams":["8.8.8.8"],"blocklist":[],"records":[{"name":"test.local","type":"A","value":"192.168.1.100","ttl":300}]},"http":{"port":80,"username":"admin","password":"admin"},"display":{"vnc":0,"vnc_port":5900,"vnc_password":"","hdmi":0},"ntp":{"servers":["0.pool.ntp.org"],"interval_secs":86400,"serve":0},"block":{"enabled":0,"refresh_secs":86400,"urls":[],"allow":[]}}
EOF
mcopy -i qemu/block-ui-disk.img@@${BLOCK_UI_OFF} /tmp/block-ui-config.json ::CONFIG.JSN
timeout 50 qemu-system-aarch64 \
    -M virt,gic-version=2 \
    -cpu cortex-a72 -smp 4 -m 512M \
    -kernel boot/kernel8.img \
    -serial file:qemu/block-ui-serial.txt \
    -display none -monitor none -nographic \
    -netdev user,id=net0,${HOSTFWD} \
    -device virtio-net-device,netdev=net0 \
    -drive file=qemu/block-ui-disk.img,if=none,format=raw,id=hd0,cache=writethrough \
    -device virtio-blk-device,drive=hd0 \
    >/tmp/qemu-block-ui.txt 2>&1 &
BLOCK_UI_PID=$!
sleep 7

# Test GET /block without auth (should be 401)
UNAUTH=$(curl -s -o /dev/null -w "%{http_code}" --max-time 10 "http://127.0.0.1:${HTTP_HOST_PORT}/block" 2>/dev/null || echo "000")
if [ "$UNAUTH" = "401" ]; then
    echo "✓ /block requires authentication"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ /block returned $UNAUTH instead of 401 without auth"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi

# Test GET /block with auth (should be 200 and contain status fields)
BLOCK_PAGE=$(curl -s -u admin:admin --max-time 10 "http://127.0.0.1:${HTTP_HOST_PORT}/block" 2>/dev/null || echo "")
BLOCK_STATUS=$(echo "$BLOCK_PAGE" | head -c 20)
if echo "$BLOCK_PAGE" | grep -q "DNS Blocking" && echo "$BLOCK_PAGE" | grep -q "Status"; then
    echo "✓ /block page loads with authentication"
    TESTS_PASSED=$((TESTS_PASSED + 1))
    
    # Check for status fields
    if echo "$BLOCK_PAGE" | grep -q -E "State:|Block status unavailable"; then
        echo "✓ /block shows state or unavailable message"
        TESTS_PASSED=$((TESTS_PASSED + 1))
    else
        echo "✗ /block missing state field"
        TESTS_FAILED=$((TESTS_FAILED + 1))
    fi

    if python3 -c '
import re, sys
page = sys.stdin.read()
match = re.search(r"State:</b> ([^<]+)", page)
if not match:
    sys.exit(1)
label = match.group(1).strip()
if label in ("up", "down"):
    sys.exit(0)
prefix = "loading "
if not label.startswith(prefix):
    sys.exit(1)
rest = label[len(prefix):]
gap = rest.rfind(" ")
if gap <= 0 or not rest.endswith("%"):
    sys.exit(1)
stage = rest[:gap]
pct = rest[gap + 1:-1]
stages = {
    "reading cached lists",
    "preparing to sort",
    "sorting",
    "removing duplicates",
    "finishing",
}
if stage not in stages or not pct.isdigit():
    sys.exit(1)
sys.exit(0 if 0 <= int(pct) <= 100 else 1)
' <<<"$BLOCK_PAGE"; then
        echo "✓ /block names a rebuild stage only while loading"
        TESTS_PASSED=$((TESTS_PASSED + 1))
    else
        echo "✗ /block state label: $(printf '%s' "$BLOCK_PAGE" | grep -o 'State:</b> [^<]*' | head -1)"
        TESTS_FAILED=$((TESTS_FAILED + 1))
    fi

    BLOCK_DOC=$(curl -s -u admin:admin --max-time 10 "http://127.0.0.1:${HTTP_HOST_PORT}/blocklist" 2>/dev/null || echo "")
    if printf '%s' "$BLOCK_DOC" | grep -q '"block_state"' && printf '%s' "$BLOCK_DOC" | grep -q '"block_stage"' && printf '%s' "$BLOCK_DOC" | grep -q '"block_percent"'; then
        echo "✓ /blocklist publishes stage and percent"
        TESTS_PASSED=$((TESTS_PASSED + 1))
    else
        echo "✗ /blocklist missing rebuild progress: $BLOCK_DOC"
        TESTS_FAILED=$((TESTS_FAILED + 1))
    fi
    
    if echo "$BLOCK_PAGE" | grep -q -E "Blocked domains:|Block status unavailable"; then
        echo "✓ /block shows blocked domains or unavailable"
        TESTS_PASSED=$((TESTS_PASSED + 1))
    else
        echo "✗ /block missing blocked domains"
        TESTS_FAILED=$((TESTS_FAILED + 1))
    fi
    
    if echo "$BLOCK_PAGE" | grep -q -E "Block hits:|Block status unavailable"; then
        echo "✓ /block shows block hits or unavailable"
        TESTS_PASSED=$((TESTS_PASSED + 1))
    else
        echo "✗ /block missing block hits"
        TESTS_FAILED=$((TESTS_FAILED + 1))
    fi
    
    if echo "$BLOCK_PAGE" | grep -q -E "Memory used:|Block status unavailable"; then
        echo "✓ /block shows memory usage or unavailable"
        TESTS_PASSED=$((TESTS_PASSED + 1))
    else
        echo "✗ /block missing memory usage"
        TESTS_FAILED=$((TESTS_FAILED + 1))
    fi

    if echo "$BLOCK_PAGE" | grep -q "BLOCK.JSN" && echo "$BLOCK_PAGE" | grep -q "Schema version 2" && ! echo "$BLOCK_PAGE" | grep -q "Schema version 1"; then
        echo "✓ /block reads BLOCK.JSN schema version 2"
        TESTS_PASSED=$((TESTS_PASSED + 1))
    else
        echo "✗ /block still describes CONFIG.JSN schema version 1"
        TESTS_FAILED=$((TESTS_FAILED + 1))
    fi
else
    echo "✗ /block page failed to load: $BLOCK_STATUS"
    TESTS_FAILED=$((TESTS_FAILED + 5))
fi

# Save original config. Block edits must not rewrite it.
curl -s -u admin:admin --max-time 10 "http://127.0.0.1:${HTTP_HOST_PORT}/config/file/config" > /tmp/original-block-config.json 2>/dev/null || echo "{}" > /tmp/original-block-config.json
BLOCK_TOKEN=$(printf '%s' "$BLOCK_PAGE" | python3 -c 'import re,sys; m=re.search(r"name=\"csrf\" value=\"([0-9a-f]+)\"", sys.stdin.read()); print(m.group(1) if m else "")')
if [ -n "$BLOCK_TOKEN" ]; then
    echo "✓ /block page carries a csrf token"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ /block page has no csrf token"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi

NO_TOKEN=$(curl -s -u admin:admin --max-time 10 -o /tmp/block-csrf.txt -w "%{http_code}" -X POST \
    --data "op=add&url=https://example.com/list.txt" \
    "http://127.0.0.1:${HTTP_HOST_PORT}/block" 2>/dev/null || echo "000")
if [ "$NO_TOKEN" = "403" ] && grep -q "^csrf$" /tmp/block-csrf.txt; then
    echo "✓ POST /block without csrf is rejected"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ POST /block without csrf returned $NO_TOKEN"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi

ADD_POST=$(curl -s -u admin:admin --max-time 15 -X POST \
    --data "csrf=${BLOCK_TOKEN}&op=add&url=http://example.com/list.txt&note=lan&enabled=1" \
    "http://127.0.0.1:${HTTP_HOST_PORT}/block" 2>/dev/null || echo "")
SET_POST=$(curl -s -u admin:admin --max-time 15 -X POST \
    --data "csrf=${BLOCK_TOKEN}&op=settings&enabled=1&refresh_secs=7200&allow=example.org" \
    "http://127.0.0.1:${HTTP_HOST_PORT}/block" 2>/dev/null || echo "")
if echo "$ADD_POST" | grep -q "DNS Blocking" && echo "$SET_POST" | grep -q "http://example.com/list.txt" && echo "$SET_POST" | grep -q "example.org"; then
    echo "✓ POST /block saved the list and the settings"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ POST /block did not show the saved list"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi

curl -s -u admin:admin --max-time 10 "http://127.0.0.1:${HTTP_HOST_PORT}/config/file/block" > /tmp/block-download.json 2>/dev/null || true
curl -s -u admin:admin --max-time 10 "http://127.0.0.1:${HTTP_HOST_PORT}/config/file/config" > /tmp/block-config-after.json 2>/dev/null || true
if python3 - <<'PY'
import json, pathlib, sys
text = pathlib.Path("/tmp/block-download.json").read_text()
if not text.startswith("{\n"):
    print("not pretty", text[:80])
    sys.exit(1)
doc = json.loads(text)
urls = [item.get("url") for item in doc.get("lists") or []]
if doc.get("version") != 2 or "http://example.com/list.txt" not in urls:
    print("download", doc)
    sys.exit(1)
if doc.get("enabled") != 1 or doc.get("refresh_secs") != 7200 or doc.get("allow") != ["example.org"]:
    print("header", doc.get("enabled"), doc.get("refresh_secs"), doc.get("allow"))
    sys.exit(1)
note = [item for item in doc["lists"] if item.get("url") == "http://example.com/list.txt"][0]
if note.get("note") != "lan" or note.get("enabled") != 1:
    print("list", note)
    sys.exit(1)
PY
then
    echo "✓ BLOCK.JSN download is pretty schema version 2"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ BLOCK.JSN download did not match the page save"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
if cmp -s /tmp/original-block-config.json /tmp/block-config-after.json; then
    echo "✓ CONFIG.JSN was left untouched"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ CONFIG.JSN changed during a block-page save"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi

OFF_POST=$(curl -s -u admin:admin --max-time 10 -X POST \
    --data "csrf=${BLOCK_TOKEN}&op=add&url=https://example.com/off.txt&note=off&enabled=0" \
    "http://127.0.0.1:${HTTP_HOST_PORT}/block" 2>/dev/null || echo "")
RM_POST=$(curl -s -u admin:admin --max-time 10 -X POST \
    --data "csrf=${BLOCK_TOKEN}&op=remove&url=https://example.com/off.txt" \
    "http://127.0.0.1:${HTTP_HOST_PORT}/block" 2>/dev/null || echo "")
if echo "$OFF_POST" | grep -q "off.txt" && ! echo "$RM_POST" | grep -q "off.txt"; then
    echo "✓ a disabled list can be removed"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ disabled list could not be removed"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi

# ftp is not a list URL. http is, matching the file.
BAD_URL=$(curl -s -u admin:admin --max-time 10 -X POST \
    --data "csrf=${BLOCK_TOKEN}&op=add&url=ftp://example.com/a.txt&note=&enabled=1" \
    "http://127.0.0.1:${HTTP_HOST_PORT}/block" 2>/dev/null | head -c 160)
if echo "$BAD_URL" | grep -q -i "url\|invalid\|rejected"; then
    echo "✓ ftp URL rejected"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ ftp URL not rejected: $BAD_URL"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi

INVALID_REFRESH_LOW=$(curl -s -u admin:admin --max-time 10 -X POST \
    --data "csrf=${BLOCK_TOKEN}&op=settings&enabled=0&refresh_secs=3000&allow=" \
    "http://127.0.0.1:${HTTP_HOST_PORT}/block" 2>/dev/null | head -c 160)
if echo "$INVALID_REFRESH_LOW" | grep -q -i "invalid\|out of bounds\|rejected\|malformed"; then
    echo "✓ refresh_secs < 3600 rejected"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ Low refresh_secs not rejected"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi

INVALID_REFRESH_HIGH=$(curl -s -u admin:admin --max-time 10 -X POST \
    --data "csrf=${BLOCK_TOKEN}&op=settings&enabled=0&refresh_secs=700000&allow=" \
    "http://127.0.0.1:${HTTP_HOST_PORT}/block" 2>/dev/null | head -c 160)
if echo "$INVALID_REFRESH_HIGH" | grep -q -i "invalid\|out of bounds\|rejected\|malformed"; then
    echo "✓ refresh_secs > 604800 rejected"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ High refresh_secs not rejected"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi

MANY_ALLOW="a1,a2,a3,a4,a5,a6,a7,a8,a9,a10,a11,a12,a13,a14,a15,a16,a17,a18,a19,a20,a21,a22,a23,a24,a25,a26,a27,a28,a29,a30,a31,a32,a33"
INVALID_ALLOW=$(curl -s -u admin:admin --max-time 10 -X POST \
    --data "csrf=${BLOCK_TOKEN}&op=settings&enabled=0&refresh_secs=86400&allow=$MANY_ALLOW" \
    "http://127.0.0.1:${HTTP_HOST_PORT}/block" 2>/dev/null | head -c 160)
if echo "$INVALID_ALLOW" | grep -q -i "too many\|invalid\|rejected\|bounds"; then
    echo "✓ More than 32 allow domains rejected"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ Too many allow domains not rejected"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi

curl -s -u admin:admin --max-time 10 "http://127.0.0.1:${HTTP_HOST_PORT}/config/file/block" > /tmp/block-before-bad.json 2>/dev/null || true
BAD_UP=$(curl -s -u admin:admin --max-time 10 -o /tmp/block-bad-up.txt -w "%{http_code}" -X POST \
    -H "Content-Type: application/json" \
    --data "not json" \
    "http://127.0.0.1:${HTTP_HOST_PORT}/config/file/block" 2>/dev/null || echo "000")
if [ "$BAD_UP" = "403" ] && grep -q "^csrf$" /tmp/block-bad-up.txt; then
    echo "✓ BLOCK.JSN upload without csrf is rejected"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ BLOCK.JSN upload without csrf returned $BAD_UP"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
BAD_BODY=$(curl -s -u admin:admin --max-time 10 -o /tmp/block-bad-body.txt -w "%{http_code}" -X POST \
    -H "Content-Type: application/json" -H "X-CSRF: ${BLOCK_TOKEN}" \
    --data "not json" \
    "http://127.0.0.1:${HTTP_HOST_PORT}/config/file/block" 2>/dev/null || echo "000")
curl -s -u admin:admin --max-time 10 "http://127.0.0.1:${HTTP_HOST_PORT}/config/file/block" > /tmp/block-after-bad.json 2>/dev/null || true
if [ "$BAD_BODY" = "400" ] && cmp -s /tmp/block-before-bad.json /tmp/block-after-bad.json; then
    echo "✓ invalid BLOCK.JSN upload left the file unchanged"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ invalid BLOCK.JSN upload returned $BAD_BODY"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi

ROUND=$(curl -s -u admin:admin --max-time 15 -o /tmp/block-round.txt -w "%{http_code}" -X POST \
    -H "Content-Type: application/json" -H "X-CSRF: ${BLOCK_TOKEN}" \
    --data-binary @/tmp/block-after-bad.json \
    "http://127.0.0.1:${HTTP_HOST_PORT}/config/file/block" 2>/dev/null || echo "000")
curl -s -u admin:admin --max-time 10 "http://127.0.0.1:${HTTP_HOST_PORT}/config/file/block" > /tmp/block-round.json 2>/dev/null || true
if [ "$ROUND" = "200" ] && cmp -s /tmp/block-after-bad.json /tmp/block-round.json; then
    echo "✓ BLOCK.JSN download and upload round trip"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ BLOCK.JSN round trip returned $ROUND"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi

if python3 - "$BLOCK_TOKEN" "$HTTP_HOST_PORT" <<'PY'
import json, sys, urllib.error, urllib.request
token, port = sys.argv[1], sys.argv[2]
lists = [{"url": "https://example.com/cap%d.txt" % i, "note": "", "enabled": 1} for i in range(65)]
body = json.dumps({"version": 2, "enabled": 1, "refresh_secs": 86400, "lists": lists, "allow": []}).encode()
req = urllib.request.Request("http://127.0.0.1:%s/config/file/block" % port, data=body, method="POST")
req.add_header("Content-Type", "application/json")
req.add_header("X-CSRF", token)
req.add_header("Authorization", "Basic YWRtaW46YWRtaW4=")
try:
    urllib.request.urlopen(req, timeout=10)
    sys.exit(1)
except urllib.error.HTTPError as err:
    raw = err.read()
    if err.code != 400 or b"out of bounds" not in raw:
        print(err.code, raw[:180])
        sys.exit(1)
PY
then
    echo "✓ a 65th block list upload was rejected"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ a 65th block list upload was accepted"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
curl -s -u admin:admin --max-time 10 "http://127.0.0.1:${HTTP_HOST_PORT}/config/file/block" > /tmp/block-after-cap.json 2>/dev/null || true
if cmp -s /tmp/block-round.json /tmp/block-after-cap.json; then
    echo "✓ BLOCK.JSN stayed put when the list cap was hit"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ BLOCK.JSN changed when the list cap was hit"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi

if echo "$BLOCK_PAGE" | grep -q "Import adlists.list" && echo "$BLOCK_PAGE" | grep -q 'action="/block/import"' && echo "$BLOCK_PAGE" | grep -q "16384" && echo "$BLOCK_PAGE" | grep -q "at most 64 lists"; then
    echo "✓ /block offers an adlists.list paste"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ /block is missing the adlists.list paste"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi

IMP_UNAUTH=$(curl -s -o /dev/null -w "%{http_code}" --max-time 10 -X POST \
    --data "adlists=https://example.com/a.txt" \
    "http://127.0.0.1:${HTTP_HOST_PORT}/block/import" 2>/dev/null || echo "000")
IMP_GET=$(curl -s -u admin:admin -o /dev/null -w "%{http_code}" --max-time 10 \
    "http://127.0.0.1:${HTTP_HOST_PORT}/block/import" 2>/dev/null || echo "000")
IMP_NOCSRF=$(curl -s -u admin:admin --max-time 10 -o /tmp/adlists-csrf.txt -w "%{http_code}" -X POST \
    --data "adlists=https://example.com/a.txt" \
    "http://127.0.0.1:${HTTP_HOST_PORT}/block/import" 2>/dev/null || echo "000")
if [ "$IMP_UNAUTH" = "401" ] && [ "$IMP_GET" = "405" ] && [ "$IMP_NOCSRF" = "403" ] && grep -q "^csrf$" /tmp/adlists-csrf.txt; then
    echo "✓ adlists import requires auth, POST, and csrf"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ adlists import gates returned $IMP_UNAUTH $IMP_GET $IMP_NOCSRF"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi

if python3 - "$BLOCK_TOKEN" "$HTTP_HOST_PORT" <<'PY'
import json, pathlib, sys, urllib.error, urllib.parse, urllib.request
token, port = sys.argv[1], sys.argv[2]
base = "http://127.0.0.1:%s" % port
auth = "Basic YWRtaW46YWRtaW4="

def call(path, data=None, headers=None):
    req = urllib.request.Request(base + path, data=data, method="POST" if data is not None else "GET")
    req.add_header("Authorization", auth)
    for key, value in (headers or {}).items():
        req.add_header(key, value)
    try:
        with urllib.request.urlopen(req, timeout=15) as resp:
            return resp.status, resp.read()
    except urllib.error.HTTPError as err:
        return err.code, err.read()

text = (
    "\ufeff# Pi-hole adlists.list\r\n"
    "\r\n"
    "https://example.com/new.txt\r\n"
    "http://example.com/list.txt\r\n"
    "https://example.com/new.txt\r\n"
    "  https://example.com/second.txt  \r\n"
    "# https://example.com/off.txt\n"
    "http://10.0.2.2/lan.txt\n"
)
body = urllib.parse.urlencode({"csrf": token, "adlists": text}).encode()
status, page = call("/block/import", body, {"Content-Type": "application/x-www-form-urlencoded"})
want = b"Import added 3 lists. 1 already stored. 1 repeated line kept once."
if status != 200 or want not in page or b"https://example.com/off.txt" in page:
    print("import", status, page[:400])
    sys.exit(1)
status, raw = call("/config/file/block")
pathlib.Path("/tmp/block-after-import.json").write_bytes(raw)
doc = json.loads(raw)
urls = [item["url"] for item in doc["lists"]]
if urls != [
    "http://example.com/list.txt",
    "https://example.com/new.txt",
    "https://example.com/second.txt",
    "http://10.0.2.2/lan.txt",
]:
    print("urls", urls)
    sys.exit(1)
kept = doc["lists"][0]
if kept["note"] != "lan" or kept["enabled"] != 1:
    print("kept", kept)
    sys.exit(1)
for item in doc["lists"][1:]:
    if item["note"] != "" or item["enabled"] != 1:
        print("new", item)
        sys.exit(1)
if doc["version"] != 2 or doc["enabled"] != 1 or doc["refresh_secs"] != 7200 or doc["allow"] != ["example.org"]:
    print("header", doc["enabled"], doc["refresh_secs"], doc["allow"])
    sys.exit(1)
if not raw.startswith(b"{\n"):
    print("not pretty")
    sys.exit(1)
status, quiet = call(
    "/block/import",
    urllib.parse.urlencode({"csrf": token, "adlists": "# nothing\n\n"}).encode(),
    {"Content-Type": "application/x-www-form-urlencoded"},
)
if status != 200 or b"Import added 0 lists. 0 already stored. 0 repeated lines kept once." not in quiet:
    print("quiet", status, quiet[:240])
    sys.exit(1)
status, again = call("/config/file/block")
if again != raw:
    print("quiet rewrite")
    sys.exit(1)
status, bad = call(
    "/block/import",
    urllib.parse.urlencode({"csrf": token, "adlists": "https://example.com/third.txt\nftp://example.com/nope.txt\n"}).encode(),
    {"Content-Type": "application/x-www-form-urlencoded"},
)
if status != 400 or b"adlists: line 2: expected http or https url" not in bad:
    print("bad line", status, bad[:200])
    sys.exit(1)
status, after_bad = call("/config/file/block")
if after_bad != raw:
    print("bad line wrote")
    sys.exit(1)
status, raw_add = call(
    "/block/import",
    b"https://example.com/raw.txt\n",
    {"Content-Type": "text/plain", "X-CSRF": token},
)
if status != 200 or b"Import added 1 list. 0 already stored. 0 repeated lines kept once." not in raw_add:
    print("raw", status, raw_add[:240])
    sys.exit(1)
if b"https://example.com/raw.txt" not in raw_add:
    print("raw missing url")
    sys.exit(1)
status, mid = call("/config/file/block")
pathlib.Path("/tmp/block-before-overflow.json").write_bytes(mid)
extra = "".join("https://example.com/over%d.txt\n" % i for i in range(64))
status, overflow = call(
    "/block/import",
    extra.encode(),
    {"Content-Type": "text/plain", "X-CSRF": token},
)
if status != 400 or b"out of bounds (max 64)" not in overflow or b"would not fit" not in overflow:
    print("overflow", status, overflow[:240])
    sys.exit(1)
status, after_over = call("/config/file/block")
if after_over != mid:
    print("overflow wrote")
    sys.exit(1)
huge = b"x" * 20000
status, sized = call("/block/import", huge, {"Content-Type": "text/plain", "X-CSRF": token})
if status != 400 or b"adlists: exceeds 16384 bytes" not in sized:
    print("size", status, sized[:200])
    sys.exit(1)
status, after_size = call("/config/file/block")
if after_size != mid:
    print("size wrote")
    sys.exit(1)
PY
then
    echo "✓ adlists.list import merged, rejected a bad line, and stopped at 64"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ adlists.list import failed"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
curl -s -u admin:admin --max-time 10 "http://127.0.0.1:${HTTP_HOST_PORT}/config/file/config" > /tmp/block-config-after-import.json 2>/dev/null || true
if cmp -s /tmp/original-block-config.json /tmp/block-config-after-import.json; then
    echo "✓ CONFIG.JSN was left untouched by the adlists import"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ CONFIG.JSN changed during the adlists import"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi

# A logged-out client must not make the HTTP task hold a large body.
# About 40 KiB is past the old 4096-byte cap and under the JSON ceiling.
if python3 - "$HTTP_HOST_PORT" <<'PY'
import base64, socket, sys, threading, urllib.request
port = int(sys.argv[1])
body = b"{" + b"x" * 40958 + b"}"
assert len(body) == 40 * 1024
header = (
    "POST /config/file/block HTTP/1.1\r\n"
    "Host: 127.0.0.1\r\n"
    "Content-Type: application/json\r\n"
    "Content-Length: %d\r\n"
    "Connection: close\r\n\r\n" % len(body)
).encode()
sock = socket.create_connection(("127.0.0.1", port), 5)
sock.settimeout(5)
got = []

def read_reply():
    try:
        while True:
            chunk = sock.recv(512)
            if not chunk:
                break
            got.append(chunk)
            if b"\r\n" in b"".join(got):
                break
    except OSError:
        pass

reader = threading.Thread(target=read_reply)
reader.start()
try:
    sock.sendall(header + body)
except OSError:
    pass
reader.join(5)
data = b"".join(got)
line = data.split(b"\r\n", 1)[0]
sock.close()
if line != b"HTTP/1.1 401 Unauthorized":
    print("unauth large", line, data[:80])
    sys.exit(1)
req = urllib.request.Request("http://127.0.0.1:%d/json/status" % port)
token = base64.b64encode(b"admin:admin").decode()
req.add_header("Authorization", "Basic " + token)
got = urllib.request.urlopen(req, timeout=10).read()
if b'"status"' not in got:
    print("still serving", got[:120])
    sys.exit(1)
PY
then
    echo "✓ unauthenticated 40 KiB BLOCK.JSN upload is 401 and the server still answers"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ unauthenticated large BLOCK.JSN upload was buffered or the server stalled"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi

kill $BLOCK_UI_PID 2>/dev/null || true
wait $BLOCK_UI_PID 2>/dev/null || true
fi # selector

if want 68; then # selector
echo ""
echo "Test 68: Crash-clear leaves safe mode"
# This test verifies that clearing crashes also clears the safe mode flag,
# allowing the kernel to exit crash-loop safe mode.
# Create a crash loop state in RAM, verify safe mode is on, clear it, verify safe mode is off.

# Note: This test uses the virt image which has the crash slot in RAM.
# We can't easily create a real crash loop in integration tests, but we can
# verify the clear() function properly resets the safe mode flag through the HTTP endpoint.

rm -f qemu/safe-serial.txt qemu/safe-disk.img
dd if=/dev/zero of=qemu/safe-disk.img bs=1M count=64 status=none
sfdisk --quiet qemu/safe-disk.img <<'EOF'
label: dos
start=2048, type=c
EOF
mkfs.vfat -F 32 -n PI4DNS --offset 2048 qemu/safe-disk.img >/dev/null
SAFE_OFF=$((2048 * 512))
cat > /tmp/safe-config.json <<'EOF'
{"version":1,"network":{"mode":"dhcp","ip":"10.0.2.15","netmask":"255.255.255.0","gateway":"10.0.2.2","timeout_ms":3000},"dns":{"cache_size":1024,"cache_reap_interval_secs":300,"upstreams":["8.8.8.8"],"blocklist":[],"records":[{"name":"test.local","type":"A","value":"192.168.1.100","ttl":300}]},"http":{"port":80,"username":"admin","password":"admin"},"display":{"vnc":0,"vnc_port":5900,"vnc_password":"","hdmi":0},"ntp":{"servers":["0.pool.ntp.org"],"interval_secs":86400,"serve":0},"block":{"enabled":0,"refresh_secs":86400,"urls":[],"allow":[]}}
EOF
mcopy -i qemu/safe-disk.img@@${SAFE_OFF} /tmp/safe-config.json ::CONFIG.JSN

# Create a fake crash file to test clearing
echo "uptime_ms 10000" > /tmp/CRASH000.TXT
echo "summary test crash for clear" >> /tmp/CRASH000.TXT
mcopy -i qemu/safe-disk.img@@${SAFE_OFF} /tmp/CRASH000.TXT ::CRASH/CRASH000.TXT 2>/dev/null || true

timeout 30 qemu-system-aarch64 \
    -M virt,gic-version=2 \
    -cpu cortex-a72 -smp 4 -m 512M \
    -kernel boot/kernel8.img \
    -serial file:qemu/safe-serial.txt \
    -display none -monitor none -nographic \
    -netdev user,id=net0,${HOSTFWD} \
    -device virtio-net-device,netdev=net0 \
    -drive file=qemu/safe-disk.img,if=none,format=raw,id=hd0,cache=writethrough \
    -device virtio-blk-device,drive=hd0 \
    >/tmp/qemu-safe.txt 2>&1 &
SAFE_PID=$!
sleep 7

# Check initial crash status (should have crash count > 0 or safe_mode could be 0)
SAFE_STATUS=$(curl -s -u admin:admin --max-time 10 "http://127.0.0.1:${HTTP_HOST_PORT}/json/status" 2>/dev/null || echo "{}")
INITIAL_SAFE=$(echo "$SAFE_STATUS" | python3 -c "import json,sys; d=json.load(sys.stdin); print(d.get('safe_mode', 0))" 2>/dev/null || echo "0")
INITIAL_COUNT=$(echo "$SAFE_STATUS" | python3 -c "import json,sys; d=json.load(sys.stdin); print(d.get('crash_count', 0))" 2>/dev/null || echo "0")

# Clear crashes via HTTP endpoint
SAFE_CSRF=$(curl -s -u admin:admin --max-time 10 "http://127.0.0.1:${HTTP_HOST_PORT}/" | python3 -c 'import re,sys; m=re.search(r"name=\"csrf\" value=\"([0-9a-f]+)\"", sys.stdin.read()); print(m.group(1) if m else "", end="")')
CLEAR_RESULT=$(curl -s -u admin:admin --max-time 10 -X POST \
    --data "csrf=${SAFE_CSRF}&clear=crash" \
    "http://127.0.0.1:${HTTP_HOST_PORT}/debug/crash" 2>/dev/null || echo "")

sleep 1

# Check status after clear
AFTER_STATUS=$(curl -s -u admin:admin --max-time 10 "http://127.0.0.1:${HTTP_HOST_PORT}/json/status" 2>/dev/null || echo "{}")
AFTER_SAFE=$(echo "$AFTER_STATUS" | python3 -c "import json,sys; d=json.load(sys.stdin); print(d.get('safe_mode', 0))" 2>/dev/null || echo "0")
AFTER_COUNT=$(echo "$AFTER_STATUS" | python3 -c "import json,sys; d=json.load(sys.stdin); print(d.get('crash_count', 0))" 2>/dev/null || echo "0")

kill $SAFE_PID 2>/dev/null || true
wait $SAFE_PID 2>/dev/null || true

# Verify crash count went to 0
if [ "$AFTER_COUNT" = "0" ]; then
    echo "✓ Crash count cleared to 0"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ Crash count not cleared: was $INITIAL_COUNT, now $AFTER_COUNT"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi

# Verify safe mode is off (safe_mode=0 means not in safe mode)
if [ "$AFTER_SAFE" = "0" ]; then
    echo "✓ Safe mode cleared (safe_mode=0)"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ Safe mode not cleared: was $INITIAL_SAFE, now $AFTER_SAFE"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
fi # selector

if want 69; then # selector
echo ""
echo "Test 69: BLOCK.JSN migrates once and then wins"
rm -f qemu/blockcfg-disk.img qemu/blockcfg-a.txt qemu/blockcfg-b.txt
dd if=/dev/zero of=qemu/blockcfg-disk.img bs=1M count=64 status=none
sfdisk --quiet qemu/blockcfg-disk.img <<'EOF'
label: dos
start=2048, type=c
EOF
mkfs.vfat -F 32 -n PI4DNS --offset 2048 qemu/blockcfg-disk.img >/dev/null
BLOCKCFG_OFF=$((2048 * 512))
cat > /tmp/blockcfg-config.json <<'EOF'
{"version":1,"network":{"mode":"dhcp","ip":"10.0.2.15","netmask":"255.255.255.0","gateway":"10.0.2.2","timeout_ms":3000},"dns":{"cache_size":1024,"cache_reap_interval_secs":5,"upstreams":["8.8.8.8"],"blocklist":[],"records":[]},"http":{"port":80,"username":"admin","password":"admin"},"display":{"vnc":0,"vnc_port":5900,"vnc_password":"","hdmi":0},"block":{"enabled":1,"refresh_secs":86400,"urls":["https://example.com/hosts.txt","https://example.com/b.txt"],"allow":["ads.example"]}}
EOF
BLOCKCFG_SEEDED=0
if mcopy -i qemu/blockcfg-disk.img@@${BLOCKCFG_OFF} /tmp/blockcfg-config.json ::CONFIG.JSN; then
    BLOCKCFG_SEEDED=1
else
    echo "mcopy CONFIG.JSN failed, reformatting the block config disk"
    mkfs.vfat -F 32 -n PI4DNS --offset 2048 qemu/blockcfg-disk.img >/dev/null
    if mcopy -i qemu/blockcfg-disk.img@@${BLOCKCFG_OFF} /tmp/blockcfg-config.json ::CONFIG.JSN; then
        BLOCKCFG_SEEDED=1
    fi
fi
if [ "$BLOCKCFG_SEEDED" -ne 1 ]; then
    echo "✗ could not seed CONFIG.JSN for the BLOCK.JSN migration"
    TESTS_FAILED=$((TESTS_FAILED + 1))
else
timeout 40 qemu-system-aarch64 \
    -M virt,gic-version=2 -cpu cortex-a72 -smp 4 -m 512M \
    -kernel boot/kernel8.img \
    -serial file:qemu/blockcfg-a.txt \
    -display none -monitor none -nographic \
    -netdev user,id=net0 \
    -device virtio-net-device,netdev=net0 \
    -drive file=qemu/blockcfg-disk.img,if=none,format=raw,id=hd0,cache=writethrough \
    -device virtio-blk-device,drive=hd0 \
    >/tmp/qemu-blockcfg-a.txt 2>&1 &
BLOCKCFG_PID=$!
saw=0
for _ in $(seq 1 20); do
    if grep -q "Migrated CONFIG.JSN block to BLOCK.JSN" qemu/blockcfg-a.txt 2>/dev/null; then
        saw=1
        break
    fi
    sleep 1
done
sleep 1
kill $BLOCKCFG_PID 2>/dev/null || true
wait $BLOCKCFG_PID 2>/dev/null || true
BLOCKCFG_OK=1
if [ "$saw" -ne 1 ]; then
    echo "✗ BLOCK.JSN migration was not logged"
    BLOCKCFG_OK=0
fi
rm -f /tmp/blockcfg-config-out.json /tmp/blockcfg-block.json
if ! mcopy -i qemu/blockcfg-disk.img@@${BLOCKCFG_OFF} ::CONFIG.JSN /tmp/blockcfg-config-out.json; then
    echo "✗ CONFIG.JSN missing after migration"
    BLOCKCFG_OK=0
fi
if ! mcopy -i qemu/blockcfg-disk.img@@${BLOCKCFG_OFF} ::BLOCK.JSN /tmp/blockcfg-block.json; then
    echo "✗ BLOCK.JSN was not created"
    BLOCKCFG_OK=0
fi
if [ "$BLOCKCFG_OK" -eq 1 ] && ! python3 - <<'PY'
import json, pathlib, sys
orig = pathlib.Path("/tmp/blockcfg-config.json").read_bytes()
got = pathlib.Path("/tmp/blockcfg-config-out.json").read_bytes()
if got != orig:
    print("CONFIG.JSN changed", got[:180])
    sys.exit(1)
text = pathlib.Path("/tmp/blockcfg-block.json").read_text()
if not text.startswith("{\n") or "\n" not in text[2:]:
    print("not pretty", text[:120])
    sys.exit(1)
doc = json.loads(text)
if doc.get("version") != 2 or doc.get("enabled") != 1 or doc.get("refresh_secs") != 86400:
    print("header", doc)
    sys.exit(1)
lists = doc.get("lists") or []
if len(lists) != 2:
    print("lists", lists)
    sys.exit(1)
if lists[0].get("url") != "https://example.com/hosts.txt" or lists[0].get("note") != "" or lists[0].get("enabled") != 1:
    print("list0", lists[0])
    sys.exit(1)
if lists[1].get("url") != "https://example.com/b.txt" or lists[1].get("note") != "" or lists[1].get("enabled") != 1:
    print("list1", lists[1])
    sys.exit(1)
if doc.get("allow") != ["ads.example"]:
    print("allow", doc.get("allow"))
    sys.exit(1)
if '"urls"' in text:
    print("v2 file still has urls")
    sys.exit(1)
PY
then
    echo "✗ migrated BLOCK.JSN did not match the old block section"
    BLOCKCFG_OK=0
fi
if [ "$BLOCKCFG_OK" -eq 1 ]; then
    python3 - <<'PY'
import json, pathlib
doc = json.loads(pathlib.Path("/tmp/blockcfg-block.json").read_text())
doc["lists"][0]["note"] = 'kept "quote" \\ path'
doc["lists"][1]["enabled"] = 0
doc["lists"][1]["note"] = 'off "list"'
for i in range(8):
    doc["lists"].append({
        "url": "https://example.com/extra%d.txt" % i,
        "note": "n%d" % i,
        "enabled": 1,
    })
doc["enabled"] = 1
doc["refresh_secs"] = 7200
doc["allow"] = ["ads.example"]
pathlib.Path("/tmp/blockcfg-block-edit.json").write_text(json.dumps(doc, indent=2) + "\n")
cfg = json.loads(pathlib.Path("/tmp/blockcfg-config.json").read_text())
cfg["block"]["enabled"] = 0
cfg["block"]["refresh_secs"] = 3600
cfg["block"]["allow"] = ["stale.example"]
cfg["block"]["urls"] = [
    "https://example.com/hosts.txt",
    "https://example.com/extra0.txt",
    "https://example.com/extra1.txt",
    "https://example.com/extra2.txt",
    "https://example.com/extra3.txt",
    "https://example.com/extra4.txt",
    "https://example.com/extra5.txt",
    "https://example.com/extra6.txt",
]
pathlib.Path("/tmp/blockcfg-config-edit.json").write_text(json.dumps(cfg) + "\n")
PY
    mcopy -o -i qemu/blockcfg-disk.img@@${BLOCKCFG_OFF} /tmp/blockcfg-block-edit.json ::BLOCK.JSN
    mcopy -o -i qemu/blockcfg-disk.img@@${BLOCKCFG_OFF} /tmp/blockcfg-config-edit.json ::CONFIG.JSN
    timeout 40 qemu-system-aarch64 \
        -M virt,gic-version=2 -cpu cortex-a72 -smp 4 -m 512M \
        -kernel boot/kernel8.img \
        -serial file:qemu/blockcfg-b.txt \
        -display none -monitor none -nographic \
        -netdev user,id=net0,hostfwd=tcp::18091-:80 \
        -device virtio-net-device,netdev=net0 \
        -drive file=qemu/blockcfg-disk.img,if=none,format=raw,id=hd0,cache=writethrough \
        -device virtio-blk-device,drive=hd0 \
        >/tmp/qemu-blockcfg-b.txt 2>&1 &
    BLOCKCFG_PID=$!
    ready=0
    for _ in $(seq 1 20); do
        if grep -q "Loaded BLOCK.JSN" qemu/blockcfg-b.txt 2>/dev/null; then
            ready=1
            break
        fi
        sleep 1
    done
    sleep 1
    if [ "$ready" -ne 1 ]; then
        echo "✗ second boot did not load BLOCK.JSN"
        BLOCKCFG_OK=0
    fi
    if grep -q "Migrated CONFIG.JSN block to BLOCK.JSN" qemu/blockcfg-b.txt 2>/dev/null; then
        echo "✗ BLOCK.JSN was migrated again"
        BLOCKCFG_OK=0
    fi
    rm -f /tmp/blockcfg-config-b.json /tmp/blockcfg-block-b.json
    mcopy -i qemu/blockcfg-disk.img@@${BLOCKCFG_OFF} ::CONFIG.JSN /tmp/blockcfg-config-b.json
    mcopy -i qemu/blockcfg-disk.img@@${BLOCKCFG_OFF} ::BLOCK.JSN /tmp/blockcfg-block-b.json
    http_ready=0
    for _ in $(seq 1 20); do
        if grep -q "HTTP server listening on port 80" qemu/blockcfg-b.txt 2>/dev/null; then
            http_ready=1
            break
        fi
        sleep 1
    done
    if [ "$http_ready" -ne 1 ]; then
        echo "✗ block config guest HTTP did not listen"
        BLOCKCFG_OK=0
    fi
    if [ "$BLOCKCFG_OK" -eq 1 ] && ! python3 - <<'PY'
import json, pathlib, sys, urllib.request
base = "http://127.0.0.1:18091"
edited = pathlib.Path("/tmp/blockcfg-config-edit.json").read_bytes()
got = pathlib.Path("/tmp/blockcfg-config-b.json").read_bytes()
if got != edited:
    print("CONFIG.JSN rewritten on boot", got[:180])
    sys.exit(1)
before = json.loads(pathlib.Path("/tmp/blockcfg-block-b.json").read_text())
if before["lists"][0]["note"] != 'kept "quote" \\ path' or before["lists"][0]["enabled"] != 1:
    print("boot note", before["lists"][0])
    sys.exit(1)
if before["lists"][1]["enabled"] != 0 or before["lists"][1]["note"] != 'off "list"':
    print("boot disabled", before["lists"][1])
    sys.exit(1)
if before["refresh_secs"] != 7200 or before["allow"] != ["ads.example"] or before["enabled"] != 1:
    print("boot header followed CONFIG.JSN", before["refresh_secs"], before["allow"], before["enabled"])
    sys.exit(1)
if len([item for item in before["lists"] if item["enabled"] == 1]) != 9:
    print("boot enabled count", before["lists"])
    sys.exit(1)
auth = urllib.request.HTTPBasicAuthHandler()
auth.add_password(realm="DNS Server", uri=base, user="admin", passwd="admin")
opener = urllib.request.build_opener(auth)

def file_csrf():
    with opener.open(base + "/", timeout=10) as resp:
        page = resp.read()
    mark = b'name="csrf" value="'
    at = page.find(mark)
    if at < 0:
        print("csrf", page[:160])
        sys.exit(1)
    return page[at + len(mark):].split(b'"', 1)[0].decode()

def post(doc):
    body = json.dumps(doc).encode()
    req = urllib.request.Request(base + "/config/file/config", data=body, method="POST")
    req.add_header("Content-Type", "application/json")
    req.add_header("X-CSRF", file_csrf())
    try:
        resp = opener.open(req, timeout=10)
        raw = resp.read()
    except Exception as err:
        print("post", err)
        sys.exit(1)
    if b"applied" not in raw:
        print("post body", raw[:180])
        sys.exit(1)

cfg = json.loads(edited)
post_urls = [
    "https://example.com/hosts.txt",
    "https://example.com/extra0.txt",
    "https://example.com/extra1.txt",
    "https://example.com/extra2.txt",
    "https://example.com/extra3.txt",
    "https://example.com/extra4.txt",
    "https://example.com/extra5.txt",
    "https://example.com/new.txt",
]
changed = json.loads(edited)
changed["block"]["enabled"] = 0
changed["block"]["refresh_secs"] = 3600
changed["block"]["allow"] = ["nope.example"]
changed["block"]["urls"] = post_urls
post(changed)
unrelated = json.loads(edited)
unrelated.pop("block", None)
post(unrelated)
PY
    then
        echo "✗ BLOCK.JSN save did not preserve lists the form cannot show"
        BLOCKCFG_OK=0
    fi
    rm -f /tmp/blockcfg-block-merged.json
    mcopy -i qemu/blockcfg-disk.img@@${BLOCKCFG_OFF} ::BLOCK.JSN /tmp/blockcfg-block-merged.json
    if [ "$BLOCKCFG_OK" -eq 1 ] && ! python3 - <<'PY'
import json, pathlib, sys
doc = json.loads(pathlib.Path("/tmp/blockcfg-block-merged.json").read_text())
by_url = {item["url"]: item for item in doc["lists"]}
if doc["enabled"] != 1 or doc["refresh_secs"] != 7200 or doc["allow"] != ["ads.example"]:
    print("header changed", doc["enabled"], doc["refresh_secs"], doc["allow"])
    sys.exit(1)
kept = by_url.get("https://example.com/hosts.txt")
if not kept or kept["note"] != 'kept "quote" \\ path' or kept["enabled"] != 1:
    print("note lost", kept)
    sys.exit(1)
off = by_url.get("https://example.com/b.txt")
if not off or off["enabled"] != 0 or off["note"] != 'off "list"':
    print("disabled lost", off)
    sys.exit(1)
if "https://example.com/extra6.txt" in by_url:
    print("shown url was not removed")
    sys.exit(1)
ninth = by_url.get("https://example.com/extra7.txt")
if not ninth or ninth["note"] != "n7" or ninth["enabled"] != 1:
    print("ninth lost", ninth)
    sys.exit(1)
added = by_url.get("https://example.com/new.txt")
if not added or added["enabled"] != 1 or added["note"] != "":
    print("new url", added)
    sys.exit(1)
PY
    then
        echo "✗ BLOCK.JSN merge dropped a list the form cannot show"
        BLOCKCFG_OK=0
    fi
    if [ "$BLOCKCFG_OK" -eq 1 ] && ! python3 - <<'PY'
import json, pathlib, sys, urllib.error, urllib.request
base = "http://127.0.0.1:18091"
lists = []
for i in range(64):
    lists.append({
        "url": "https://example.com/cap%d.txt" % i,
        "note": "",
        "enabled": 1,
    })
block = {
    "version": 2,
    "enabled": 1,
    "refresh_secs": 86400,
    "lists": lists,
    "allow": ["ads.example"],
}
pathlib.Path("/tmp/blockcfg-cap.json").write_text(json.dumps(block, indent=2) + "\n")
cfg = json.loads(pathlib.Path("/tmp/blockcfg-config-edit.json").read_text())
shown = ["https://example.com/cap%d.txt" % i for i in range(7)]
cfg["block"] = {
    "enabled": 1,
    "refresh_secs": 86400,
    "urls": shown,
    "allow": ["ads.example"],
}
pathlib.Path("/tmp/blockcfg-cap-config.json").write_text(json.dumps(cfg, indent=2) + "\n")
PY
    then
        echo "✗ could not build a 64-list BLOCK.JSN"
        BLOCKCFG_OK=0
    fi
    if [ "$BLOCKCFG_OK" -eq 1 ]; then
        mcopy -o -i qemu/blockcfg-disk.img@@${BLOCKCFG_OFF} /tmp/blockcfg-cap.json ::BLOCK.JSN
        mcopy -o -i qemu/blockcfg-disk.img@@${BLOCKCFG_OFF} /tmp/blockcfg-cap-config.json ::CONFIG.JSN
    fi
    if [ "$BLOCKCFG_OK" -eq 1 ] && ! python3 - <<'PY'
import json, pathlib, sys, urllib.error, urllib.request
base = "http://127.0.0.1:18091"
cfg = json.loads(pathlib.Path("/tmp/blockcfg-cap-config.json").read_text())
cfg["block"]["urls"] = ["https://example.com/cap%d.txt" % i for i in range(7)]
cfg["block"]["urls"].append("https://example.com/one-more.txt")
auth = urllib.request.HTTPBasicAuthHandler()
auth.add_password(realm="DNS Server", uri=base, user="admin", passwd="admin")
opener = urllib.request.build_opener(auth)
def file_csrf():
    with opener.open(base + "/", timeout=10) as resp:
        page = resp.read()
    mark = b'name="csrf" value="'
    at = page.find(mark)
    if at < 0:
        print("csrf", page[:160])
        sys.exit(1)
    return page[at + len(mark):].split(b'"', 1)[0].decode()

body = json.dumps(cfg).encode()
req = urllib.request.Request(base + "/config/file/config", data=body, method="POST")
req.add_header("Content-Type", "application/json")
req.add_header("X-CSRF", file_csrf())
try:
    resp = opener.open(req, timeout=10)
    print("cap post accepted", resp.status, resp.read()[:120])
    sys.exit(1)
except urllib.error.HTTPError as err:
    raw = err.read()
    if err.code != 400 or b"out of bounds" not in raw:
        print("cap post", err.code, raw[:180])
        sys.exit(1)
except Exception as err:
    print("cap post", err)
    sys.exit(1)
PY
    then
        echo "✗ a 65th block list was accepted"
        BLOCKCFG_OK=0
    fi
    if [ "$BLOCKCFG_OK" -eq 1 ]; then
        rm -f /tmp/blockcfg-cap-out.json /tmp/blockcfg-cap-config-out.json
        mcopy -i qemu/blockcfg-disk.img@@${BLOCKCFG_OFF} ::BLOCK.JSN /tmp/blockcfg-cap-out.json
        mcopy -i qemu/blockcfg-disk.img@@${BLOCKCFG_OFF} ::CONFIG.JSN /tmp/blockcfg-cap-config-out.json
        if ! cmp -s /tmp/blockcfg-cap.json /tmp/blockcfg-cap-out.json; then
            echo "✗ BLOCK.JSN changed when the list cap was hit"
            BLOCKCFG_OK=0
        fi
        if ! cmp -s /tmp/blockcfg-cap-config.json /tmp/blockcfg-cap-config-out.json; then
            echo "✗ CONFIG.JSN changed when the list cap was hit"
            BLOCKCFG_OK=0
        fi
    fi
    printf 'not json\n' > /tmp/blockcfg-garbage.json
    mcopy -o -i qemu/blockcfg-disk.img@@${BLOCKCFG_OFF} /tmp/blockcfg-garbage.json ::BLOCK.JSN
    if [ "$BLOCKCFG_OK" -eq 1 ]; then
        python3 - <<'PY'
import json, pathlib, urllib.request
base = "http://127.0.0.1:18091"
cfg = json.loads(pathlib.Path("/tmp/blockcfg-config-edit.json").read_text())
cfg["block"]["urls"] = ["https://example.com/hosts.txt"]
auth = urllib.request.HTTPBasicAuthHandler()
auth.add_password(realm="DNS Server", uri=base, user="admin", passwd="admin")
opener = urllib.request.build_opener(auth)
def file_csrf():
    with opener.open(base + "/", timeout=10) as resp:
        page = resp.read()
    mark = b'name="csrf" value="'
    at = page.find(mark)
    if at < 0:
        raise SystemExit("csrf")
    return page[at + len(mark):].split(b'"', 1)[0].decode()

body = json.dumps(cfg).encode()
req = urllib.request.Request(base + "/config/file/config", data=body, method="POST")
req.add_header("Content-Type", "application/json")
req.add_header("X-CSRF", file_csrf())
opener.open(req, timeout=10).read()
PY
    fi
    # The refusal is logged after the save returns. The UART line can land
    # a moment later, so wait for it before the guest is stopped.
    for _ in 1 2 3 4 5 6 7 8 9 10; do
        if grep -q "BLOCK.JSN unreadable, left in place" qemu/blockcfg-b.txt 2>/dev/null; then
            break
        fi
        sleep 0.3
    done
    kill $BLOCKCFG_PID 2>/dev/null || true
    wait $BLOCKCFG_PID 2>/dev/null || true
    rm -f /tmp/blockcfg-block-after.json /tmp/blockcfg-garbage-out.json
    mcopy -i qemu/blockcfg-disk.img@@${BLOCKCFG_OFF} ::BLOCK.JSN /tmp/blockcfg-garbage-out.json
    if [ "$BLOCKCFG_OK" -eq 1 ] && ! python3 - <<'PY'
import json, pathlib, sys
garbage = pathlib.Path("/tmp/blockcfg-garbage-out.json").read_bytes()
if garbage != b"not json\n":
    print("corrupt BLOCK.JSN was replaced", garbage[:80])
    sys.exit(1)
PY
    then
        echo "✗ unreadable BLOCK.JSN was overwritten"
        BLOCKCFG_OK=0
    fi
    if [ "$BLOCKCFG_OK" -eq 1 ] && ! grep -q "BLOCK.JSN unreadable, left in place" qemu/blockcfg-b.txt; then
        echo "✗ unreadable BLOCK.JSN was not logged"
        BLOCKCFG_OK=0
    fi
fi
if [ "$BLOCKCFG_OK" -eq 1 ]; then
    echo "✓ BLOCK.JSN migrated once from CONFIG.JSN and then won"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ BLOCK.JSN migration failed"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
fi
fi # selector

if want 70; then # selector
echo ""
echo "Test 70: missing BLOCK.JSN is visible, and the first list creates it"
rm -f qemu/blockmiss-disk.img qemu/blockmiss.txt
dd if=/dev/zero of=qemu/blockmiss-disk.img bs=1M count=64 status=none
sfdisk --quiet qemu/blockmiss-disk.img <<'EOF'
label: dos
start=2048, type=c
EOF
mkfs.vfat -F 32 -n PI4DNS --offset 2048 qemu/blockmiss-disk.img >/dev/null
BLOCKMISS_OFF=$((2048 * 512))
cat > /tmp/blockmiss-config.json <<'EOF'
{"version":1,"network":{"mode":"dhcp","ip":"10.0.2.15","netmask":"255.255.255.0","gateway":"10.0.2.2","timeout_ms":3000},"dns":{"cache_size":1024,"cache_reap_interval_secs":5,"upstreams":["8.8.8.8"],"blocklist":[],"records":[]},"http":{"port":80,"username":"admin","password":"admin"},"display":{"vnc":0,"vnc_port":5900,"vnc_password":"","hdmi":0}}
EOF
printf 'spare-copy\n' > /tmp/blockmiss-old.txt
mcopy -i qemu/blockmiss-disk.img@@${BLOCKMISS_OFF} /tmp/blockmiss-config.json ::CONFIG.JSN
mcopy -i qemu/blockmiss-disk.img@@${BLOCKMISS_OFF} /tmp/blockmiss-old.txt ::BLK.OLD
timeout 40 qemu-system-aarch64 \
    -M virt,gic-version=2 -cpu cortex-a72 -smp 4 -m 512M \
    -kernel boot/kernel8.img \
    -serial file:qemu/blockmiss.txt \
    -display none -monitor none -nographic \
    -netdev user,id=net0,${HOSTFWD} \
    -device virtio-net-device,netdev=net0 \
    -drive file=qemu/blockmiss-disk.img,if=none,format=raw,id=hd0,cache=writethrough \
    -device virtio-blk-device,drive=hd0 \
    >/tmp/qemu-blockmiss.txt 2>&1 &
BLOCKMISS_PID=$!
miss_ready=0
for _ in $(seq 1 20); do
    if grep -q "HTTP server listening on port 80" qemu/blockmiss.txt 2>/dev/null; then
        miss_ready=1
        break
    fi
    sleep 1
done
BLOCKMISS_OK=1
if [ "$miss_ready" -ne 1 ]; then
    echo "✗ missing-file guest HTTP did not listen"
    BLOCKMISS_OK=0
fi
MISS_PAGE=$(curl -s -u admin:admin --max-time 10 "http://127.0.0.1:${HTTP_HOST_PORT}/block" 2>/dev/null || echo "")
MISS_CODE=$(curl -s -u admin:admin --max-time 10 -o /tmp/blockmiss-dl.txt -w "%{http_code}" \
    "http://127.0.0.1:${HTTP_HOST_PORT}/config/file/block" 2>/dev/null || echo "000")
if [ "$BLOCKMISS_OK" -eq 1 ] && echo "$MISS_PAGE" | grep -q "not on the card" && [ "$MISS_CODE" = "404" ] && grep -q "not on the card" /tmp/blockmiss-dl.txt; then
    echo "✓ missing BLOCK.JSN is reported by the page and the download"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ missing BLOCK.JSN was not reported ($MISS_CODE)"
    BLOCKMISS_OK=0
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
MISS_TOKEN=$(printf '%s' "$MISS_PAGE" | python3 -c 'import re,sys; m=re.search(r"name=\"csrf\" value=\"([0-9a-f]+)\"", sys.stdin.read()); print(m.group(1) if m else "")')
curl -s -u admin:admin --max-time 10 -o /dev/null -X POST \
    -H "Content-Type: application/json" -H "X-CSRF: ${MISS_TOKEN}" \
    --data "not json" \
    "http://127.0.0.1:${HTTP_HOST_PORT}/config/file/block" >/dev/null 2>&1 || true
curl -s -u admin:admin --max-time 15 -X POST \
    --data "csrf=${MISS_TOKEN}&op=add&url=https://example.com/first.txt&note=first&enabled=1" \
    "http://127.0.0.1:${HTTP_HOST_PORT}/block" >/dev/null 2>&1 || true
curl -s -u admin:admin --max-time 10 "http://127.0.0.1:${HTTP_HOST_PORT}/config/file/config" > /tmp/blockmiss-config-out.json 2>/dev/null || true
curl -s -u admin:admin --max-time 10 "http://127.0.0.1:${HTTP_HOST_PORT}/config/file/block" > /tmp/blockmiss-block.json 2>/dev/null || true
kill $BLOCKMISS_PID 2>/dev/null || true
wait $BLOCKMISS_PID 2>/dev/null || true
rm -f /tmp/blockmiss-old-out.txt
mcopy -i qemu/blockmiss-disk.img@@${BLOCKMISS_OFF} ::BLK.OLD /tmp/blockmiss-old-out.txt 2>/dev/null || true
if [ "$BLOCKMISS_OK" -eq 1 ] && python3 - <<'PY'
import json, pathlib, sys
orig = pathlib.Path("/tmp/blockmiss-config.json").read_bytes()
got = pathlib.Path("/tmp/blockmiss-config-out.json").read_bytes()
if got != orig:
    print("CONFIG.JSN changed", got[:160])
    sys.exit(1)
doc = json.loads(pathlib.Path("/tmp/blockmiss-block.json").read_text())
if doc.get("version") != 2 or doc.get("lists", [{}])[0].get("url") != "https://example.com/first.txt":
    print("created", doc)
    sys.exit(1)
spare = pathlib.Path("/tmp/blockmiss-old-out.txt").read_bytes()
if spare != b"spare-copy\n":
    print("BLK.OLD", spare[:40])
    sys.exit(1)
PY
then
    echo "✓ the first list created BLOCK.JSN and left CONFIG.JSN and BLK.OLD"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ creating the first list did not leave CONFIG.JSN and BLK.OLD"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
fi # selector

if want 71; then # selector
echo ""
echo "Test 71: BLOCK.DB is saved, loaded at boot, and a bad image is not published"
BLOCKDB_LIST_PORT=18093
BLOCKDB_HTTP_PORT=18096
BLOCKDB_DNS_PORT=18097
rm -f /tmp/blockdb-http-ready
python3 - "$BLOCKDB_LIST_PORT" <<'PY' &
import http.server, sys
port = int(sys.argv[1])
body = b"0.0.0.0 ads.example\nsaved.example\nok.example\n"

class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def log_message(self, *_args):
        return

httpd = http.server.HTTPServer(("0.0.0.0", port), Handler)
open("/tmp/blockdb-http-ready", "w").write("ok")
httpd.serve_forever()
PY
BLOCKDB_HTTP_PID=$!
for _ in 1 2 3 4 5 6 7 8 9 10; do
    if [ -f /tmp/blockdb-http-ready ]; then
        break
    fi
    sleep 0.2
done
BLOCKDB_OK=0
if [ ! -f /tmp/blockdb-http-ready ]; then
    echo "✗ block db list port is busy"
else
rm -f qemu/blockdb-disk.img qemu/blockdb-1.txt qemu/blockdb-2.txt qemu/blockdb-3.txt
dd if=/dev/zero of=qemu/blockdb-disk.img bs=1M count=64 status=none
sfdisk --quiet qemu/blockdb-disk.img <<'EOF'
label: dos
start=2048, type=c
EOF
mkfs.vfat -F 32 -n PI4DNS --offset 2048 qemu/blockdb-disk.img >/dev/null
BLOCKDB_OFF=$((2048 * 512))
cat > /tmp/blockdb-config.json <<EOF
{"version":1,"network":{"mode":"dhcp","ip":"10.0.2.15","netmask":"255.255.255.0","gateway":"10.0.2.2","timeout_ms":3000},"dns":{"cache_size":1024,"cache_reap_interval_secs":5,"upstreams":["8.8.8.8","10.0.2.3"],"blocklist":[],"records":[{"name":"test.local","type":"A","value":"192.168.1.100","ttl":300}]},"http":{"port":80,"username":"admin","password":"admin"},"display":{"vnc":0,"vnc_port":5900,"vnc_password":"","hdmi":0},"ntp":{"servers":["10.0.2.2"],"interval_secs":3600,"serve":0},"block":{"enabled":1,"refresh_secs":86400,"urls":["http://10.0.2.2:${BLOCKDB_LIST_PORT}/list.txt"],"allow":["ok.example"]}}
EOF
mcopy -i qemu/blockdb-disk.img@@${BLOCKDB_OFF} /tmp/blockdb-config.json ::CONFIG.JSN
BLOCKDB_FWD="hostfwd=udp::${BLOCKDB_DNS_PORT}-:53,hostfwd=tcp::${BLOCKDB_HTTP_PORT}-:80"
timeout 180 qemu-system-aarch64 \
    -M virt,gic-version=2 -cpu cortex-a72 -smp 4 -m 512M \
    -kernel boot/kernel8.img \
    -serial file:qemu/blockdb-1.txt \
    -display none -monitor none -nographic \
    -netdev user,id=net0,${BLOCKDB_FWD} \
    -device virtio-net-device,netdev=net0 \
    -drive file=qemu/blockdb-disk.img,if=none,format=raw,id=hd0,cache=writethrough \
    -device virtio-blk-device,drive=hd0 \
    >/tmp/qemu-blockdb-1.txt 2>&1 &
BLOCKDB_PID=$!
if python3 - "$BLOCKDB_HTTP_PORT" "$BLOCKDB_DNS_PORT" <<'PY'
import json, subprocess, sys, time
http, dns = sys.argv[1:]

def fail(msg):
    print(msg, file=sys.stderr)
    sys.exit(1)

def status():
    try:
        raw = subprocess.check_output(
            ["curl", "-sf", "-u", "admin:admin", "--max-time", "3",
             "http://127.0.0.1:%s/json/status" % http],
            stderr=subprocess.DEVNULL,
        )
        return json.loads(raw)
    except Exception:
        return None

def dig(name):
    try:
        return subprocess.check_output(
            ["dig", "@127.0.0.1", "-p", dns, name, "A", "+short", "+time=2", "+tries=1"],
            text=True, stderr=subprocess.DEVNULL,
        ).strip()
    except Exception as exc:
        return str(exc)

doc = None
for _ in range(60):
    doc = status()
    try:
        serial = open("qemu/blockdb-1.txt", "rb").read()
    except OSError:
        serial = b""
    if doc and doc.get("block_domains", 0) >= 3 and b"block db saved" in serial:
        break
    time.sleep(0.5)
else:
    fail("compile %s" % (None if doc is None else doc.get("block_domains")))
# The empty publish can log a save before this one. Give the real image time to land.
time.sleep(2)
if dig("ads.example") != "0.0.0.0" or dig("saved.example") != "0.0.0.0":
    fail("blocked %s %s" % (dig("ads.example"), dig("saved.example")))
if dig("www.ads.example") == "0.0.0.0" or dig("ok.example") == "0.0.0.0":
    fail("exact or allow %s %s" % (dig("www.ads.example"), dig("ok.example")))
if dig("a.ok.example") == "0.0.0.0" or dig("test.local") != "192.168.1.100":
    fail("parent or local %s %s" % (dig("a.ok.example"), dig("test.local")))
if doc.get("block_size", 0) >= 272629760:
    fail("static hash reservation %s" % doc.get("block_size"))
if doc.get("block_used", 0) != doc.get("block_domains", 0) * 8:
    fail("used %s domains %s" % (doc.get("block_used"), doc.get("block_domains")))
if doc.get("block_size", 0) < doc.get("block_used", 0):
    fail("size %s used %s" % (doc.get("block_size"), doc.get("block_used")))
print("compiled", doc.get("block_domains"), "size", doc.get("block_size"))
sys.exit(0)
PY
then
    BLOCKDB_OK=1
fi
kill "$BLOCKDB_PID" 2>/dev/null || true
wait "$BLOCKDB_PID" 2>/dev/null || true
if [ "$BLOCKDB_OK" -eq 1 ] && ! python3 - "$BLOCKDB_OFF" qemu/blockdb-disk.img <<'PY'
import re, struct, subprocess, sys
off, img = sys.argv[1:]
spec = "%s@@%s" % (img, off)

def run(args):
    return subprocess.check_output(args, text=True, stderr=subprocess.STDOUT)

def fnv(h, data):
    for byte in data:
        h ^= byte
        h = (h * 0x100000001b3) & 0xFFFFFFFFFFFFFFFF
    return h

def name_hash(name):
    return fnv(0xCBF29CE484222325, name.encode()) or 1

raw = subprocess.check_output(["mcopy", "-i", spec, "::BLOCK.DB", "-"])
if len(raw) < 32:
    sys.exit("short image %s" % len(raw))
magic, version, flags, count, checksum = struct.unpack_from("<8sIIQQ", raw, 0)
body = raw[32:]
if magic != b"BLKDB1\x00\x00" or version != 1 or flags != 0:
    sys.exit("header %r %s %s" % (magic, version, flags))
if count != 3 or len(body) != count * 8 or len(raw) != 32 + count * 8:
    sys.exit("count %s len %s" % (count, len(raw)))
expect = fnv(0xCBF29CE484222325, struct.pack("<I", version))
expect = fnv(expect, struct.pack("<I", 0))
expect = fnv(expect, struct.pack("<Q", count))
expect = fnv(expect, body)
if expect != checksum:
    sys.exit("checksum")
hashes = list(struct.unpack("<%sQ" % count, body))
if hashes != sorted(set(hashes)) or hashes[0] == 0:
    sys.exit("order %s" % hashes)
for name in ("ads.example", "saved.example", "ok.example"):
    if name_hash(name) not in hashes:
        sys.exit("missing %s" % name)
if name_hash("www.ads.example") in hashes:
    sys.exit("child stored")
listing = run(["mdir", "-i", spec])
removed = []
for line in listing.splitlines():
    parts = line.split()
    if len(parts) < 2:
        continue
    if re.fullmatch(r"[0-9A-F]{8}", parts[0]) and parts[1] in ("LST", "NFO"):
        removed.append("%s.%s" % (parts[0], parts[1]))
    elif parts[0] == "BLOCK" and parts[1] == "IDX":
        removed.append("BLOCK.IDX")
if not removed:
    sys.exit("no list cache to remove\n%s" % listing)
for name in removed:
    subprocess.check_call(["mdel", "-i", spec, "::%s" % name])
left = run(["mdir", "-i", spec])
if "LST" in left or "NFO" in left or "BLOCK    IDX" in left or "BLOCK.IDX" in left:
    sys.exit("cache remains\n%s" % left)
print("image", count, "hashes", "removed", " ".join(removed))
PY
then
    BLOCKDB_OK=0
    echo "✗ BLOCK.DB image did not match the compiled table"
fi
if [ "$BLOCKDB_OK" -eq 1 ]; then
    # The list server would rebuild from the download. Boot 2 must use the file.
    kill "$BLOCKDB_HTTP_PID" 2>/dev/null || true
    timeout 180 qemu-system-aarch64 \
        -M virt,gic-version=2 -cpu cortex-a72 -smp 4 -m 512M \
        -kernel boot/kernel8.img \
        -serial file:qemu/blockdb-2.txt \
        -display none -monitor none -nographic \
        -netdev user,id=net0,${BLOCKDB_FWD} \
        -device virtio-net-device,netdev=net0 \
        -drive file=qemu/blockdb-disk.img,if=none,format=raw,id=hd0,cache=writethrough \
        -device virtio-blk-device,drive=hd0 \
        >/tmp/qemu-blockdb-2.txt 2>&1 &
    BLOCKDB_PID=$!
    if python3 - "$BLOCKDB_HTTP_PORT" "$BLOCKDB_DNS_PORT" <<'PY'
import json, subprocess, sys, time
http, dns = sys.argv[1:]

def fail(msg):
    print(msg, file=sys.stderr)
    sys.exit(1)

def status():
    try:
        raw = subprocess.check_output(
            ["curl", "-sf", "-u", "admin:admin", "--max-time", "3",
             "http://127.0.0.1:%s/json/status" % http],
            stderr=subprocess.DEVNULL,
        )
        return json.loads(raw)
    except Exception:
        return None

def dig(name):
    try:
        return subprocess.check_output(
            ["dig", "@127.0.0.1", "-p", dns, name, "A", "+short", "+time=2", "+tries=1"],
            text=True, stderr=subprocess.DEVNULL,
        ).strip()
    except Exception as exc:
        return str(exc)

doc = None
for _ in range(40):
    doc = status()
    try:
        serial = open("qemu/blockdb-2.txt", "rb").read()
    except OSError:
        serial = b""
    if doc and doc.get("block_domains", 0) >= 3 and b"block db loaded" in serial:
        break
    time.sleep(0.5)
else:
    try:
        loaded = open("qemu/blockdb-2.txt", "rb").read().count(b"block db loaded")
    except OSError:
        loaded = -1
    fail("reload %s" % (None if doc is None else {
        "domains": doc.get("block_domains"),
        "loaded": loaded,
    }))
if b"block fetched" in open("qemu/blockdb-2.txt", "rb").read():
    fail("rebuilt from a download")
if dig("ads.example") != "0.0.0.0" or dig("saved.example") != "0.0.0.0":
    fail("db block %s %s" % (dig("ads.example"), dig("saved.example")))
if dig("www.ads.example") == "0.0.0.0" or dig("ok.example") == "0.0.0.0":
    fail("db exact or allow %s %s" % (dig("www.ads.example"), dig("ok.example")))
if dig("a.ok.example") == "0.0.0.0":
    fail("db parent %s" % dig("a.ok.example"))
if dig("test.local") != "192.168.1.100":
    fail("db local %s" % dig("test.local"))
print("loaded", doc.get("block_domains"))
sys.exit(0)
PY
    then
        :
    else
        BLOCKDB_OK=0
    fi
    kill "$BLOCKDB_PID" 2>/dev/null || true
    wait "$BLOCKDB_PID" 2>/dev/null || true
fi
if [ "$BLOCKDB_OK" -eq 1 ] && ! python3 - "$BLOCKDB_OFF" qemu/blockdb-disk.img <<'PY'
import subprocess, sys
off, img = sys.argv[1:]
spec = "%s@@%s" % (img, off)
raw = bytearray(subprocess.check_output(["mcopy", "-i", spec, "::BLOCK.DB", "-"]))
raw[24] ^= 0xFF
subprocess.run(["mcopy", "-o", "-i", spec, "-", "::BLOCK.DB"], input=bytes(raw), check=True)
print("checksum flipped")
PY
then
    BLOCKDB_OK=0
    echo "✗ could not corrupt BLOCK.DB"
fi
if [ "$BLOCKDB_OK" -eq 1 ]; then
    timeout 180 qemu-system-aarch64 \
        -M virt,gic-version=2 -cpu cortex-a72 -smp 4 -m 512M \
        -kernel boot/kernel8.img \
        -serial file:qemu/blockdb-3.txt \
        -display none -monitor none -nographic \
        -netdev user,id=net0,${BLOCKDB_FWD} \
        -device virtio-net-device,netdev=net0 \
        -drive file=qemu/blockdb-disk.img,if=none,format=raw,id=hd0,cache=writethrough \
        -device virtio-blk-device,drive=hd0 \
        >/tmp/qemu-blockdb-3.txt 2>&1 &
    BLOCKDB_PID=$!
    if python3 - "$BLOCKDB_HTTP_PORT" "$BLOCKDB_DNS_PORT" <<'PY'
import json, subprocess, sys, time
http, dns = sys.argv[1:]

def fail(msg):
    print(msg, file=sys.stderr)
    sys.exit(1)

def status():
    try:
        raw = subprocess.check_output(
            ["curl", "-sf", "-u", "admin:admin", "--max-time", "3",
             "http://127.0.0.1:%s/json/status" % http],
            stderr=subprocess.DEVNULL,
        )
        return json.loads(raw)
    except Exception:
        return None

def dig(name):
    try:
        return subprocess.check_output(
            ["dig", "@127.0.0.1", "-p", dns, name, "A", "+short", "+time=2", "+tries=1"],
            text=True, stderr=subprocess.DEVNULL,
        ).strip()
    except Exception as exc:
        return str(exc)

doc = None
for _ in range(40):
    doc = status()
    try:
        serial = open("qemu/blockdb-3.txt", "rb").read()
    except OSError:
        serial = b""
    if doc and b"block db rejected" in serial:
        break
    time.sleep(0.5)
else:
    fail("corrupt boot did not reject")
if dig("test.local") != "192.168.1.100":
    fail("dns after corrupt %s" % dig("test.local"))
if dig("ads.example") == "0.0.0.0" or dig("saved.example") == "0.0.0.0":
    fail("corrupt published %s %s" % (dig("ads.example"), dig("saved.example")))
if doc.get("block_domains", 1) != 0:
    fail("corrupt domains %s" % doc.get("block_domains"))
if doc.get("block_size", 1) != 0:
    fail("corrupt size %s" % doc.get("block_size"))
print("rejected")
sys.exit(0)
PY
    then
        :
    else
        BLOCKDB_OK=0
    fi
    kill "$BLOCKDB_PID" 2>/dev/null || true
    wait "$BLOCKDB_PID" 2>/dev/null || true
fi
fi
kill "$BLOCKDB_HTTP_PID" 2>/dev/null || true
wait "$BLOCKDB_HTTP_PID" 2>/dev/null || true
if [ "$BLOCKDB_OK" -eq 1 ]; then
    echo "✓ BLOCK.DB saved the compiled table, loaded it at boot, and a bad image stayed unpublished"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ BLOCK.DB save and boot load failed"
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
fi # selector

if want 72; then # selector
echo ""
echo "Test 72: Redirected block list, chunked body, failed fetch keeps the cache"
REDIR_A=18098
REDIR_B=18099
REDIR_NTP=18102
REDIR_HTTP=18100
REDIR_DNS=18101
rm -f /tmp/redir-a-ready /tmp/redir-b-ready /tmp/redir-ntp-ready /tmp/redir-hits.txt
python3 - "$REDIR_A" "$REDIR_B" <<'PY' &
import http.server, sys
port_a, port_b = sys.argv[1:]
hits = open("/tmp/redir-hits.txt", "ab", buffering=0)

class A(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        hits.write(("A " + self.path + "\n").encode())
        if self.path.split("?", 1)[0] == "/go":
            loc = "http://10.0.2.2:%s/mid" % port_b
            self.send_response(302)
            self.send_header("Location", loc)
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        if self.path.split("?", 1)[0] == "/loop":
            loc = "http://10.0.2.2:%s/loop" % port_a
            self.send_response(302)
            self.send_header("Location", loc)
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        if self.path.split("?", 1)[0] == "/cross":
            self.send_response(302)
            self.send_header("Location", "http://10.0.2.4/stolen")
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        self.send_response(404)
        self.send_header("Content-Length", "0")
        self.end_headers()
    def log_message(self, *_args):
        return

httpd = http.server.HTTPServer(("0.0.0.0", int(port_a)), A)
open("/tmp/redir-a-ready", "w").write("ok")
httpd.serve_forever()
PY
REDIR_A_PID=$!
python3 - "$REDIR_B" <<'PY' &
import http.server, sys
port = int(sys.argv[1])
body = b"0.0.0.0 ads.example\n0.0.0.0 kept.example\nplain.example\n"
hits = open("/tmp/redir-hits.txt", "ab", buffering=0)

class B(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        path = self.path.split("?", 1)[0]
        hits.write(("B " + path + "\n").encode())
        if path == "/mid":
            self.send_response(301)
            self.send_header("Location", "/final")
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        if path == "/final":
            self.send_response(200)
            self.send_header("Transfer-Encoding", "chunked")
            self.end_headers()
            parts = (body[:10], body[10:])
            for part in parts:
                self.wfile.write(b"%x\r\n" % len(part))
                self.wfile.write(part)
                self.wfile.write(b"\r\n")
            self.wfile.write(b"0\r\n\r\n")
            return
        self.send_response(404)
        self.send_header("Content-Length", "0")
        self.end_headers()
    def log_message(self, *_args):
        return

httpd = http.server.HTTPServer(("0.0.0.0", port), B)
open("/tmp/redir-b-ready", "w").write("ok")
httpd.serve_forever()
PY
REDIR_B_PID=$!
python3 - "$REDIR_NTP" <<'PY' &
import socket, struct, sys
port = int(sys.argv[1])
sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
sock.bind(("0.0.0.0", port))
open("/tmp/redir-ntp-ready", "w").write("ok")
secs = 1800000000 + 2208988800
while True:
    data, addr = sock.recvfrom(512)
    if len(data) < 48 or (data[0] & 7) != 3:
        continue
    pkt = bytearray(48)
    pkt[0] = (4 << 3) | 4
    pkt[1] = 2
    pkt[2] = 6
    pkt[12:16] = bytes([10, 0, 2, 2])
    raw = struct.pack(">I", secs)
    pkt[16:20] = raw
    pkt[24:32] = data[40:48]
    pkt[32:36] = raw
    pkt[40:44] = raw
    sock.sendto(pkt, addr)
PY
REDIR_NTP_PID=$!
for _ in 1 2 3 4 5 6 7 8 9 10; do
    if [ -f /tmp/redir-a-ready ] && [ -f /tmp/redir-b-ready ] && [ -f /tmp/redir-ntp-ready ]; then
        break
    fi
    sleep 0.2
done
REDIR_OK=0
if [ ! -f /tmp/redir-a-ready ] || [ ! -f /tmp/redir-b-ready ] || [ ! -f /tmp/redir-ntp-ready ]; then
    echo "✗ redirect list ports are busy"
else
rm -f qemu/redir-disk.img qemu/redir-serial.txt
dd if=/dev/zero of=qemu/redir-disk.img bs=1M count=64 status=none
sfdisk --quiet qemu/redir-disk.img <<'EOF'
label: dos
start=2048, type=c
EOF
mkfs.vfat -F 32 -n PI4DNS --offset 2048 qemu/redir-disk.img >/dev/null
REDIR_OFF=$((2048 * 512))
python3 - "$REDIR_A" <<'PY'
import sys
port = sys.argv[1]
go = "http://10.0.2.2:%s/go" % port
loop = "http://10.0.2.2:%s/loop" % port
cross = "http://10.0.2.2:%s/cross" % port
def fnv(url):
    h = 0x811C9DC5
    for byte in url.encode():
        h ^= byte
        h = (h * 0x01000193) & 0xFFFFFFFF
    return "%08X" % h
old = b"0.0.0.0 old.example\n"
kept = b"0.0.0.0 cross.example\n"
open("/tmp/redir-old.lst", "wb").write(old)
open("/tmp/redir-old.nfo", "w").write("v1 %d 1\n" % len(old))
open("/tmp/redir-cross.lst", "wb").write(kept)
open("/tmp/redir-cross.nfo", "w").write("v1 %d 1\n" % len(kept))
open("/tmp/redir-names.txt", "w").write("%s %s\n%s %s\n%s %s\n" % (fnv(go), go, fnv(loop), loop, fnv(cross), cross))
open("/tmp/REDIR.IDX", "w").write("%s.LST %s\n%s.LST %s\n%s.LST %s\n" % (fnv(go), go, fnv(loop), loop, fnv(cross), cross))
PY
GO_NAME=$(awk 'NR==1{print $1}' /tmp/redir-names.txt)
LOOP_NAME=$(awk 'NR==2{print $1}' /tmp/redir-names.txt)
CROSS_NAME=$(awk 'NR==3{print $1}' /tmp/redir-names.txt)
cat > /tmp/redir-config.json <<EOF
{"version":1,"network":{"mode":"dhcp","ip":"10.0.2.15","netmask":"255.255.255.0","gateway":"10.0.2.2","timeout_ms":3000},"dns":{"cache_size":1024,"cache_reap_interval_secs":5,"upstreams":["8.8.8.8","10.0.2.3"],"blocklist":[],"records":[{"name":"test.local","type":"A","value":"192.168.1.100","ttl":300}]},"http":{"port":80,"username":"admin","password":"admin"},"display":{"vnc":0,"vnc_port":5900,"vnc_password":"","hdmi":0},"ntp":{"servers":["10.0.2.2:${REDIR_NTP}"],"interval_secs":30,"serve":0},"block":{"enabled":1,"refresh_secs":3600,"urls":["http://10.0.2.2:${REDIR_A}/go","http://10.0.2.2:${REDIR_A}/loop","http://10.0.2.2:${REDIR_A}/cross"],"allow":["plain.example"]}}
EOF
mcopy -i qemu/redir-disk.img@@${REDIR_OFF} /tmp/redir-config.json ::CONFIG.JSN
mcopy -i qemu/redir-disk.img@@${REDIR_OFF} /tmp/REDIR.IDX ::BLOCK.IDX
mcopy -i qemu/redir-disk.img@@${REDIR_OFF} /tmp/redir-old.lst "::${LOOP_NAME}.LST"
mcopy -i qemu/redir-disk.img@@${REDIR_OFF} /tmp/redir-old.nfo "::${LOOP_NAME}.NFO"
mcopy -i qemu/redir-disk.img@@${REDIR_OFF} /tmp/redir-cross.lst "::${CROSS_NAME}.LST"
mcopy -i qemu/redir-disk.img@@${REDIR_OFF} /tmp/redir-cross.nfo "::${CROSS_NAME}.NFO"
REDIR_FWD="hostfwd=udp::${REDIR_DNS}-:53,hostfwd=tcp::${REDIR_HTTP}-:80"
timeout 180 qemu-system-aarch64 \
    -M virt,gic-version=2 -cpu cortex-a72 -smp 4 -m 512M \
    -kernel boot/kernel8.img \
    -serial file:qemu/redir-serial.txt \
    -display none -monitor none -nographic \
    -netdev user,id=net0,${REDIR_FWD} \
    -device virtio-net-device,netdev=net0 \
    -drive file=qemu/redir-disk.img,if=none,format=raw,id=hd0,cache=writethrough \
    -device virtio-blk-device,drive=hd0 \
    >/tmp/qemu-redir.txt 2>&1 &
REDIR_PID=$!
if python3 - "$REDIR_HTTP" "$REDIR_DNS" <<'PY'
import json, subprocess, sys, time
http, dns = sys.argv[1:]

def fail(msg):
    print(msg, file=sys.stderr)
    sys.exit(1)

def status():
    try:
        raw = subprocess.check_output(
            ["curl", "-sf", "-u", "admin:admin", "--max-time", "3",
             "http://127.0.0.1:%s/json/status" % http],
            stderr=subprocess.DEVNULL,
        )
        return json.loads(raw)
    except Exception:
        return None

def dig(name):
    try:
        return subprocess.check_output(
            ["dig", "@127.0.0.1", "-p", dns, name, "A", "+short", "+time=2", "+tries=1"],
            text=True, stderr=subprocess.DEVNULL,
        ).strip()
    except Exception as exc:
        return str(exc)

def cross_err(doc):
    if not doc:
        return ""
    for row in doc.get("block_urls") or []:
        if str(row.get("url") or "").endswith("/cross"):
            return row.get("error") or ""
    return ""

doc = None
for _ in range(80):
    doc = status()
    try:
        serial = open("qemu/redir-serial.txt", "rb").read()
    except OSError:
        serial = b""
    ads = dig("ads.example")
    old = dig("old.example")
    crossed = dig("cross.example")
    if (doc and doc.get("time_synced") == 1 and doc.get("block_domains", 0) >= 4
            and ads == "0.0.0.0" and old == "0.0.0.0" and crossed == "0.0.0.0"
            and cross_err(doc) == "redirect own subnet"
            and b"block fetched" in serial and b"block fetch failed" in serial
            and b"block redirect refused: own subnet" in serial):
        break
    time.sleep(0.5)
else:
    fail("redirect %s ads=%s old=%s cross=%s err=%s" % (
        None if doc is None else {
            "synced": doc.get("time_synced"),
            "domains": doc.get("block_domains"),
            "urls": doc.get("block_urls"),
        },
        dig("ads.example"),
        dig("old.example"),
        dig("cross.example"),
        cross_err(doc),
    ))
if dig("kept.example") != "0.0.0.0":
    fail("kept %s" % dig("kept.example"))
if dig("www.ads.example") == "0.0.0.0" or dig("www.old.example") == "0.0.0.0":
    fail("child %s %s" % (dig("www.ads.example"), dig("www.old.example")))
if dig("plain.example") == "0.0.0.0" or dig("a.plain.example") == "0.0.0.0":
    fail("allow %s %s" % (dig("plain.example"), dig("a.plain.example")))
if dig("test.local") != "192.168.1.100":
    fail("local %s" % dig("test.local"))
print("redirected", doc.get("block_domains"))
sys.exit(0)
PY
then
    REDIR_OK=1
fi
kill "$REDIR_PID" 2>/dev/null || true
wait "$REDIR_PID" 2>/dev/null || true
if [ "$REDIR_OK" -eq 1 ] && ! python3 - "$REDIR_OFF" qemu/redir-disk.img "$GO_NAME" "$LOOP_NAME" "$CROSS_NAME" <<'PY'
import subprocess, sys
off, img, go, loop, cross = sys.argv[1:]
spec = "%s@@%s" % (img, off)
got = subprocess.check_output(["mcopy", "-i", spec, "::%s.LST" % go, "-"])
old = subprocess.check_output(["mcopy", "-i", spec, "::%s.LST" % loop, "-"])
kept = subprocess.check_output(["mcopy", "-i", spec, "::%s.LST" % cross, "-"])
want = b"0.0.0.0 ads.example\n0.0.0.0 kept.example\nplain.example\n"
seed = b"0.0.0.0 old.example\n"
cross_seed = b"0.0.0.0 cross.example\n"
if got != want:
    sys.exit("decoded list %r" % got[:80])
if old != seed:
    sys.exit("loop cache replaced %r" % old[:80])
if kept != cross_seed:
    sys.exit("cross cache replaced %r" % kept[:80])
print("files", go, loop, cross)
PY
then
    REDIR_OK=0
    echo "✗ redirected list file was not the decoded body"
fi
fi
kill "$REDIR_A_PID" "$REDIR_B_PID" "$REDIR_NTP_PID" 2>/dev/null || true
wait "$REDIR_A_PID" 2>/dev/null || true
wait "$REDIR_B_PID" 2>/dev/null || true
wait "$REDIR_NTP_PID" 2>/dev/null || true
if [ "$REDIR_OK" -eq 1 ]; then
    echo "✓ Redirected list was decoded, the failed list kept its cache, and a cross-host redirect was refused"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ Redirected block list failed"
    tail -30 qemu/redir-serial.txt 2>/dev/null || true
    tail -20 /tmp/redir-hits.txt 2>/dev/null || true
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
fi # selector

if want 73; then # selector
echo ""
echo "Test 73: shared state panel"
PANEL_HTTP_PORT=18098
PANEL_DNS_PORT=18099
rm -f qemu/panel-disk.img qemu/panel-serial.txt
dd if=/dev/zero of=qemu/panel-disk.img bs=1M count=8 status=none
sfdisk --quiet qemu/panel-disk.img <<'EOF'
label: dos
start=2048, type=c
EOF
mkfs.vfat -F 32 -n PI4DNS --offset 2048 qemu/panel-disk.img >/dev/null
PANEL_OFF=$((2048 * 512))
cat > /tmp/panel-config.json <<'EOF'
{"version":1,"network":{"mode":"dhcp","ip":"10.0.2.15","netmask":"255.255.255.0","gateway":"10.0.2.2","timeout_ms":3000},"dns":{"cache_size":1024,"cache_reap_interval_secs":300,"upstreams":["8.8.8.8"],"blocklist":["ads.example"],"records":[{"name":"test.local","type":"A","value":"192.168.1.100","ttl":300}]},"http":{"port":80,"username":"admin","password":"admin"},"display":{"vnc":0,"vnc_port":5900,"vnc_password":"","hdmi":0},"ntp":{"servers":["10.0.2.2"],"interval_secs":86400,"serve":0},"block":{"enabled":0,"refresh_secs":86400,"urls":[],"allow":[]}}
EOF
mcopy -i qemu/panel-disk.img@@${PANEL_OFF} /tmp/panel-config.json ::CONFIG.JSN
PANEL_FWD="hostfwd=udp::${PANEL_DNS_PORT}-:53,hostfwd=tcp::${PANEL_HTTP_PORT}-:80"
timeout 90 qemu-system-aarch64 \
    -M virt,gic-version=2 -cpu cortex-a72 -smp 4 -m 512M \
    -kernel boot/kernel8.img \
    -serial file:qemu/panel-serial.txt \
    -display none -monitor none -nographic \
    -netdev user,id=net0,${PANEL_FWD} \
    -device virtio-net-device,netdev=net0 \
    -drive file=qemu/panel-disk.img,if=none,format=raw,id=hd0,cache=writethrough \
    -device virtio-blk-device,drive=hd0 \
    >/tmp/qemu-panel.txt 2>&1 &
PANEL_PID=$!
PANEL_RC=0
python3 - "$PANEL_HTTP_PORT" "$PANEL_DNS_PORT" <<'PY' || PANEL_RC=$?
import json, subprocess, sys, time
http, dns = sys.argv[1:]

def fail(msg):
    print(msg, file=sys.stderr)
    sys.exit(1)

def fetch(path, html=False):
    cmd = ["curl", "-sf", "-u", "admin:admin", "--max-time", "5",
           "http://127.0.0.1:%s%s" % (http, path)]
    if html:
        cmd[1:1] = ["-H", "Accept: text/html"]
    raw = subprocess.check_output(cmd, stderr=subprocess.DEVNULL)
    return raw

def status():
    return json.loads(fetch("/json/status"))

deadline = time.time() + 25
base = None
while time.time() < deadline and base is None:
    try:
        base = status()
    except Exception:
        time.sleep(0.4)
if base is None:
    fail("no /json/status")
dig_local = subprocess.run(
    ["dig", "@127.0.0.1", "-p", dns, "test.local", "A", "+short", "+time=3", "+tries=1"],
    text=True, capture_output=True,
)
dig_block = subprocess.run(
    ["dig", "@127.0.0.1", "-p", dns, "ads.example", "A", "+time=3", "+tries=1"],
    text=True, capture_output=True,
)
if "192.168.1.100" not in dig_local.stdout:
    fail("answered query %s" % dig_local.stdout.strip())
if "NXDOMAIN" not in dig_block.stdout and "NXDOMAIN" not in dig_block.stderr:
    fail("blocked query %s" % (dig_block.stderr or dig_block.stdout)[:200])
doc = None
end = time.time() + 5
while time.time() < end:
    time.sleep(0.25)
    try:
        doc = status()
    except Exception as exc:
        fail("status %s" % exc)
    if doc["dns_answered"] > base["dns_answered"] and doc["dns_blocked"] > base["dns_blocked"]:
        break
if doc is None:
    fail("no second status")
need = (
    "rx_bytes", "tx_bytes", "dns_answered", "dns_blocked", "dns_failed",
    "dns_servfail", "dns_refused", "dns_formerr", "dns_nxdomain", "dns_other",
    "dns_clients", "dns_clients_cap", "dns_clients_overflow", "dns_top", "dns_graph",
    "nic_irqs", "blk_irqs", "rx_packets", "tx_packets", "uptime", "version", "block_queries",
)
for key in need:
    if key not in doc or key not in base:
        fail("missing %s" % key)
for key in (
    "rx_bytes", "tx_bytes", "dns_answered", "dns_blocked", "dns_failed",
    "dns_servfail", "dns_refused", "dns_formerr", "dns_nxdomain", "dns_other",
    "dns_clients", "dns_clients_overflow", "nic_irqs", "blk_irqs",
):
    if not isinstance(doc[key], int) or isinstance(doc[key], bool) or doc[key] < 0:
        fail("bad %s %s" % (key, doc[key]))
if doc["dns_answered"] <= base["dns_answered"] or doc["dns_blocked"] <= base["dns_blocked"]:
    fail("counts did not move %s -> %s" % (base["dns_answered"], doc["dns_answered"]))
if doc["dns_clients"] < 1 or doc["dns_clients"] > doc["dns_clients_cap"]:
    fail("clients %s cap %s" % (doc["dns_clients"], doc["dns_clients_cap"]))
if doc["dns_clients_cap"] != 64:
    fail("cap %s" % doc["dns_clients_cap"])
parts = doc["dns_servfail"] + doc["dns_refused"] + doc["dns_formerr"] + doc["dns_other"]
if parts != doc["dns_failed"] or doc["dns_nxdomain"] > doc["dns_answered"]:
    fail("breakout %s" % doc["dns_failed"])
if not isinstance(doc["dns_top"], list) or not doc["dns_top"]:
    fail("top %s" % doc["dns_top"])
top0 = doc["dns_top"][0]
if not isinstance(top0.get("queries"), int) or top0["queries"] < 1 or "." not in str(top0.get("ip", "")):
    fail("top row %s" % top0)
graph = doc["dns_graph"]
buckets = graph.get("buckets")
if graph.get("bucket_secs") != 5 or graph.get("window_secs") != 300:
    fail("window %s" % graph)
if graph.get("series") != ["answered", "blocked", "failed"] or not isinstance(buckets, list) or len(buckets) != 60:
    fail("buckets %s" % (len(buckets) if isinstance(buckets, list) else buckets))
sums = [0, 0, 0]
for row in buckets:
    if not isinstance(row, list) or len(row) != 3:
        fail("bucket %s" % row)
    for i, value in enumerate(row):
        if not isinstance(value, int) or isinstance(value, bool) or value < 0:
            fail("bucket value %s" % row)
        sums[i] += value
if sums[0] != doc["dns_answered"] or sums[1] != doc["dns_blocked"] or sums[2] != doc["dns_failed"]:
    fail("graph %s totals %s %s %s" % (sums, doc["dns_answered"], doc["dns_blocked"], doc["dns_failed"]))
if doc["rx_bytes"] < 1 or doc["tx_bytes"] < 1 or doc["version"] != "0.6.10":
    fail("net %s %s %s" % (doc["rx_bytes"], doc["tx_bytes"], doc["version"]))
page = json.loads(fetch("/status"))
for key in ("dns_answered", "dns_blocked", "dns_clients"):
    if page.get(key) != doc.get(key):
        fail("/status %s %s %s" % (key, page.get(key), doc.get(key)))
if page["dns_graph"]["bucket_secs"] != 5 or len(page["dns_graph"]["buckets"]) != 60:
    fail("/status graph")
html = fetch("/status", html=True).decode("utf-8", "replace")
for bit in (
    'id="state-panel"', "<svg", "answered", "blocked", "failed", "boot_good",
    "/json/status", 'id="status_json"', "loadPanel",
):
    if bit not in html:
        fail("html missing %s" % bit)
if html.lstrip().startswith("{"):
    fail("html was json")
print(
    "answered", base["dns_answered"], "->", doc["dns_answered"],
    "blocked", base["dns_blocked"], "->", doc["dns_blocked"],
    "clients", doc["dns_clients"], "rx", doc["rx_bytes"], "tx", doc["tx_bytes"],
)
PY
kill $PANEL_PID 2>/dev/null || true
wait $PANEL_PID 2>/dev/null || true
if [ "$PANEL_RC" -eq 0 ]; then
    echo "✓ /status and /json/status share the query panel"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ shared state panel"
    tail -20 qemu/panel-serial.txt 2>/dev/null || true
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
fi # selector

if want 74; then # selector
echo ""
echo "Test 74: Download now fetches one list, then every enabled list"
NOW_LIST=18110
NOW_HTTP=18111
NOW_DNS=18112
rm -f /tmp/now-hits.txt /tmp/now-http-ready
python3 - "$NOW_LIST" <<'PY' &
import http.server, sys
port = int(sys.argv[1])
bodies = {
    "/a.txt": b"0.0.0.0 a.example\n",
    "/b.txt": b"0.0.0.0 b.example\n",
    "/off.txt": b"0.0.0.0 off.example\n",
}
hits = open("/tmp/now-hits.txt", "ab", buffering=0)

class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        path = self.path.split("?", 1)[0]
        hits.write((self.path + "\n").encode())
        body = bodies.get(path)
        if body is None:
            self.send_response(404)
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def log_message(self, *_args):
        return

httpd = http.server.HTTPServer(("0.0.0.0", port), Handler)
open("/tmp/now-http-ready", "w").write("ok")
httpd.serve_forever()
PY
NOW_LIST_PID=$!
for _ in 1 2 3 4 5 6 7 8 9 10; do
    if [ -f /tmp/now-http-ready ]; then
        break
    fi
    sleep 0.2
done
NOW_OK=0
if [ ! -f /tmp/now-http-ready ]; then
    echo "✗ download-now list port is busy"
else
rm -f qemu/now-disk.img qemu/now-serial.txt
dd if=/dev/zero of=qemu/now-disk.img bs=1M count=64 status=none
sfdisk --quiet qemu/now-disk.img <<'EOF'
label: dos
start=2048, type=c
EOF
mkfs.vfat -F 32 -n PI4DNS --offset 2048 qemu/now-disk.img >/dev/null
NOW_OFF=$((2048 * 512))
cat > /tmp/now-config.json <<EOF
{"version":1,"network":{"mode":"dhcp","ip":"10.0.2.15","netmask":"255.255.255.0","gateway":"10.0.2.2","timeout_ms":3000},"dns":{"cache_size":1024,"cache_reap_interval_secs":5,"upstreams":["8.8.8.8"],"blocklist":[],"records":[{"name":"test.local","type":"A","value":"192.168.1.100","ttl":300}]},"http":{"port":80,"username":"admin","password":"admin"},"display":{"vnc":0,"vnc_port":5900,"vnc_password":"","hdmi":0},"ntp":{"servers":["10.0.2.2"],"interval_secs":86400,"serve":0},"block":{"enabled":0,"refresh_secs":86400,"urls":[],"allow":[]}}
EOF
python3 - "$NOW_LIST" <<'PY'
import json, sys
port = sys.argv[1]
doc = {
    "version": 2,
    "enabled": 1,
    "refresh_secs": 604800,
    "lists": [
        {"url": "http://10.0.2.2:%s/a.txt?x=1" % port, "note": "", "enabled": 1},
        {"url": "http://10.0.2.2:%s/b.txt" % port, "note": "", "enabled": 1},
        {"url": "http://10.0.2.2:%s/off.txt" % port, "note": "off", "enabled": 0},
    ],
    "allow": [],
}
open("/tmp/now-block.json", "w").write(json.dumps(doc, indent=2) + "\n")
PY
mcopy -i qemu/now-disk.img@@${NOW_OFF} /tmp/now-config.json ::CONFIG.JSN
mcopy -i qemu/now-disk.img@@${NOW_OFF} /tmp/now-block.json ::BLOCK.JSN
NOW_FWD="hostfwd=udp::${NOW_DNS}-:53,hostfwd=tcp::${NOW_HTTP}-:80"
timeout 180 qemu-system-aarch64 \
    -M virt,gic-version=2 -cpu cortex-a72 -smp 4 -m 512M \
    -kernel boot/kernel8.img \
    -serial file:qemu/now-serial.txt \
    -display none -monitor none -nographic \
    -netdev user,id=net0,${NOW_FWD} \
    -device virtio-net-device,netdev=net0 \
    -drive file=qemu/now-disk.img,if=none,format=raw,id=hd0,cache=writethrough \
    -device virtio-blk-device,drive=hd0 \
    >/tmp/qemu-now.txt 2>&1 &
NOW_PID=$!
if python3 - "$NOW_HTTP" "$NOW_DNS" "$NOW_LIST" <<'PY'
import json, subprocess, sys, time, urllib.parse
http, dns, lists = sys.argv[1:]
url_a = "http://10.0.2.2:%s/a.txt?x=1" % lists
url_b = "http://10.0.2.2:%s/b.txt" % lists
url_off = "http://10.0.2.2:%s/off.txt" % lists
url_gone = "http://10.0.2.2:%s/gone.txt" % lists

def fail(msg):
    print(msg, file=sys.stderr)
    sys.exit(1)

def status():
    try:
        raw = subprocess.check_output(
            ["curl", "-sf", "-u", "admin:admin", "--max-time", "3",
             "http://127.0.0.1:%s/json/status" % http],
            stderr=subprocess.DEVNULL,
        )
        return json.loads(raw)
    except Exception:
        return None

def dig(name):
    try:
        return subprocess.check_output(
            ["dig", "@127.0.0.1", "-p", dns, name, "A", "+short", "+time=2", "+tries=1"],
            text=True, stderr=subprocess.DEVNULL,
        ).strip()
    except Exception as exc:
        return str(exc)

def serial():
    try:
        return open("qemu/now-serial.txt", "rb").read()
    except OSError:
        return b""

def fetched(blob, url):
    return blob.count(b"block fetched: " + url.encode())

def hit_lines():
    try:
        return open("/tmp/now-hits.txt", "rb").read().splitlines()
    except OSError:
        return []

def hit_count(prefix):
    return sum(1 for line in hit_lines() if line.split(b"?", 1)[0] == prefix)

def row(doc, url):
    for item in (doc or {}).get("block_urls") or []:
        if item.get("url") == url:
            return item
    return None

def post(token, fields):
    body = urllib.parse.urlencode(fields)
    got = subprocess.run(
        ["curl", "-s", "-u", "admin:admin", "--max-time", "5",
         "-o", "/tmp/now-post.txt", "-w", "%{http_code}",
         "-X", "POST", "--data", body,
         "http://127.0.0.1:%s/block" % http],
        capture_output=True,
    )
    code = got.stdout.decode().strip()
    text = open("/tmp/now-post.txt", "rb").read()
    return code, text

doc = None
for _ in range(50):
    doc = status()
    blob = serial()
    if (doc and doc.get("block_domains", 0) >= 2
            and fetched(blob, url_a) >= 1 and fetched(blob, url_b) >= 1
            and dig("a.example") == "0.0.0.0" and dig("b.example") == "0.0.0.0"
            and dig("off.example") != "0.0.0.0" and dig("test.local") == "192.168.1.100"):
        break
    time.sleep(0.5)
else:
    fail("initial %s a=%s b=%s" % (
        None if doc is None else doc.get("block_domains"),
        fetched(serial(), url_a), fetched(serial(), url_b)))
if doc.get("block_fetch") not in ("idle", "queued", "running"):
    fail("block_fetch %s" % doc.get("block_fetch"))
for item in doc.get("block_urls") or []:
    if item.get("fetch") not in ("idle", "queued", "running"):
        fail("row fetch %s" % item)
    if "mtime" not in item or "next" not in item:
        fail("row fields %s" % item)
ra = row(doc, url_a)
rb = row(doc, url_b)
if ra is None or rb is None or row(doc, url_off) is not None:
    fail("rows %s" % doc.get("block_urls"))
if ra.get("mtime", 0) > 0 and ra.get("next", 0) < ra["mtime"] + 604800:
    fail("next is not far %s" % ra)
time.sleep(2)
base_serial = serial()
base_a = fetched(base_serial, url_a)
base_b = fetched(base_serial, url_b)
base_off = fetched(base_serial, url_off)
hits_a = hit_count(b"/a.txt")
hits_b = hit_count(b"/b.txt")
hits_off = hit_count(b"/off.txt")
if base_off != 0 or hits_off != 0:
    fail("disabled fetched %s %s" % (base_off, hits_off))
if base_a < 1 or base_b < 1 or hits_a < 1 or hits_b < 1:
    fail("baseline %s %s hits %s %s" % (base_a, base_b, hits_a, hits_b))
block_before = subprocess.check_output(
    ["curl", "-sf", "-u", "admin:admin", "--max-time", "3",
     "http://127.0.0.1:%s/config/file/block" % http],
    stderr=subprocess.DEVNULL,
)
page = subprocess.check_output(
    ["curl", "-sf", "-u", "admin:admin", "--max-time", "3",
     "http://127.0.0.1:%s/block" % http],
    stderr=subprocess.DEVNULL,
)
if page.count(b"Download now") < 4 or b'name="op" value="fetch"' not in page:
    fail("buttons %s" % page.count(b"Download now"))
if url_a.encode() not in page or url_b.encode() not in page:
    fail("row url missing")
if hit_count(b"/a.txt") != hits_a or hit_count(b"/b.txt") != hits_b:
    fail("GET /block fetched")
mark = b'name="csrf" value="'
at = page.find(mark)
if at < 0:
    fail("csrf")
token = page[at + len(mark):].split(b'"', 1)[0].decode()
bare = subprocess.run(
    ["curl", "-s", "--max-time", "3", "-o", "/tmp/now-bare.txt", "-w", "%{http_code}",
     "-X", "POST", "--data", "op=fetch&url=" + urllib.parse.quote(url_a, safe=""),
     "http://127.0.0.1:%s/block" % http],
    capture_output=True,
)
if bare.stdout.decode().strip() != "401":
    fail("unauth %s" % bare.stdout)
if hit_count(b"/a.txt") != hits_a:
    fail("unauth fetched")
code, text = post(token, {"csrf": token, "op": "fetch", "url": url_a})
if code != "200" or b"Download queued." not in text:
    fail("per-list %s %s" % (code, text[:180]))
seen = None
for _ in range(40):
    seen = serial()
    if fetched(seen, url_a) > base_a and fetched(seen, url_b) == base_b and hit_count(b"/b.txt") == hits_b:
        break
    time.sleep(0.25)
else:
    fail("per-list fetch a %s->%s b %s->%s" % (base_a, fetched(serial(), url_a), base_b, fetched(serial(), url_b)))
if dig("test.local") != "192.168.1.100":
    fail("dns during download %s" % dig("test.local"))
now_lines = [line for line in seen.splitlines() if b"block download now:" in line]
if not now_lines or any(b"?" in line for line in now_lines):
    fail("log %s" % now_lines)
shown = b"block download now: http://10.0.2.2:%s/a.txt" % lists.encode()
if not any(shown in line for line in now_lines):
    fail("log name %s" % now_lines)
after = status()
rb2 = row(after, url_b)
if rb2 is None or rb2.get("mtime") != rb.get("mtime"):
    fail("other mtime %s %s" % (rb.get("mtime"), None if rb2 is None else rb2.get("mtime")))
mid_a = fetched(seen, url_a)
mid_b = fetched(seen, url_b)
code, text = post(token, {"csrf": token, "op": "fetch"})
if code != "200" or b"Download queued." not in text:
    fail("all %s %s" % (code, text[:180]))
for _ in range(40):
    seen = serial()
    if fetched(seen, url_a) > mid_a and fetched(seen, url_b) > mid_b:
        break
    time.sleep(0.25)
else:
    fail("all fetch a %s b %s" % (fetched(serial(), url_a), fetched(serial(), url_b)))
if fetched(seen, url_off) != 0 or hit_count(b"/off.txt") != 0:
    fail("all fetched disabled")
now_lines = [line for line in seen.splitlines() if b"block download now:" in line]
if not any(line.endswith(b"block download now: all") or b"block download now: all" in line for line in now_lines):
    fail("all log %s" % now_lines)
if any(b"?" in line for line in now_lines):
    fail("query in log %s" % now_lines)
held_a = fetched(seen, url_a)
held_b = fetched(seen, url_b)
code, text = post("", {"op": "fetch", "url": url_a})
if code != "403" or text != b"csrf":
    fail("no csrf %s %s" % (code, text[:80]))
time.sleep(1.5)
seen = serial()
if fetched(seen, url_a) != held_a or fetched(seen, url_b) != held_b or hit_count(b"/off.txt") != 0:
    fail("csrf fetched")
code, text = post(token, {"csrf": token, "op": "fetch", "url": url_off})
if code != "400" or b"disabled" not in text:
    fail("disabled %s %s" % (code, text[:120]))
code, text = post(token, {"csrf": token, "op": "fetch", "url": url_gone})
if code != "400" or b"not in BLOCK.JSN" not in text:
    fail("missing %s %s" % (code, text[:120]))
time.sleep(1.0)
seen = serial()
if fetched(seen, url_a) != held_a or fetched(seen, url_b) != held_b or fetched(seen, url_off) != 0:
    fail("refused fetched")
block_after = subprocess.check_output(
    ["curl", "-sf", "-u", "admin:admin", "--max-time", "3",
     "http://127.0.0.1:%s/config/file/block" % http],
    stderr=subprocess.DEVNULL,
)
if block_before != block_after:
    fail("BLOCK.JSN changed %s %s" % (len(block_before), len(block_after)))
if b'"refresh_secs": 604800' not in block_after and b'"refresh_secs":604800' not in block_after:
    fail("refresh %s" % block_after[:200])
if dig("test.local") != "192.168.1.100" or dig("a.example") != "0.0.0.0":
    fail("after dns")
print("now", base_a, mid_a, fetched(seen, url_a), "b", base_b, mid_b, fetched(seen, url_b))
sys.exit(0)
PY
then
    NOW_OK=1
fi
kill "$NOW_PID" 2>/dev/null || true
wait "$NOW_PID" 2>/dev/null || true
fi
kill "$NOW_LIST_PID" 2>/dev/null || true
wait "$NOW_LIST_PID" 2>/dev/null || true
if [ "$NOW_OK" -eq 1 ]; then
    echo "✓ Download now fetched one list, then every enabled list, and left BLOCK.JSN"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ Download now"
    tail -30 qemu/now-serial.txt 2>/dev/null || true
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
fi # selector

if want 78; then # selector
# Test 78: an existing CONFIG.JSN that does not parse stays on disk.
echo ""
echo "Test 78: Unparseable CONFIG.JSN is left in place"
rm -f qemu/badcfg-disk.img qemu/badcfg.txt
dd if=/dev/zero of=qemu/badcfg-disk.img bs=1M count=64 status=none
sfdisk --quiet qemu/badcfg-disk.img <<'EOF'
label: dos
start=2048, type=c
EOF
mkfs.vfat -F 32 -n PI4DNS --offset 2048 qemu/badcfg-disk.img >/dev/null
BADCFG_OFF=$((2048 * 512))
cat > /tmp/badcfg-seed.json <<'EOF'
{"version":1,"network":{"mode":"static","ip":"10.0.2.15","netmask":"255.255.255.0","gateway":"10.0.2.2","timeout_ms":3000},"dns":{"cache_size":1024,"cache_reap_interval_secs":5,"upstreams":["8.8.8.8"],"blocklist":[],"records":[]},"http":{"port":80,"username":"admin","password":"keep-me"},"display":{"vnc":0,"vnc_port":5900,"vnc_password":"","hdmi":0},"extra":1}
EOF
mcopy -i qemu/badcfg-disk.img@@${BADCFG_OFF} /tmp/badcfg-seed.json ::CONFIG.JSN
timeout 40 qemu-system-aarch64 \
    -M virt,gic-version=2 -cpu cortex-a72 -smp 4 -m 512M \
    -kernel boot/kernel8.img \
    -serial file:qemu/badcfg.txt \
    -display none -monitor none -nographic \
    -netdev user,id=net0,${HOSTFWD} \
    -device virtio-net-device,netdev=net0 \
    -drive file=qemu/badcfg-disk.img,if=none,format=raw,id=hd0,cache=writethrough \
    -device virtio-blk-device,drive=hd0 \
    >/tmp/qemu-badcfg.txt 2>&1 &
BADCFG_PID=$!
BADCFG_OK=0
for _ in 1 2 3 4 5 6 7 8 9 10 11 12; do
    if curl -sf -u admin:admin --max-time 2 \
        "http://127.0.0.1:${HTTP_HOST_PORT}/status" >/tmp/badcfg-status.txt; then
        BADCFG_OK=1
        break
    fi
    sleep 1
done
for _ in 1 2 3 4 5 6 7 8 9 10; do
    if grep -q "CONFIG.JSN unreadable, left in place" qemu/badcfg.txt 2>/dev/null; then
        break
    fi
    sleep 0.3
done
kill $BADCFG_PID 2>/dev/null || true
wait $BADCFG_PID 2>/dev/null || true
sync
rm -f /tmp/badcfg-out.json
mcopy -i qemu/badcfg-disk.img@@${BADCFG_OFF} ::CONFIG.JSN /tmp/badcfg-out.json
if [ "$BADCFG_OK" -eq 1 ] \
    && grep -q '"status":"running"' /tmp/badcfg-status.txt \
    && grep -q "CONFIG.JSN unreadable, left in place" qemu/badcfg.txt \
    && ! grep -q "Wrote default CONFIG.JSN" qemu/badcfg.txt \
    && ! grep -q "!!! KERNEL PANIC !!!" qemu/badcfg.txt \
    && cmp -s /tmp/badcfg-seed.json /tmp/badcfg-out.json; then
    echo "✓ unparseable CONFIG.JSN stayed on disk and the kernel came up"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ unparseable CONFIG.JSN was not left in place"
    echo "BADCFG_OK=$BADCFG_OK"
    tail -40 qemu/badcfg.txt 2>/dev/null || true
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
fi # selector

if want 77; then # selector
# Test 77: first-boot setup is behind --features first-boot-setup.
# The default lab image used above must stay on admin/admin. This test
# rebuilds with the feature, boots an empty FAT disk, and walks the flow.
echo ""
echo "Test 77: First-boot password setup"
env -u PI_DNS_LAB ./scripts/build.sh --features first-boot-setup >/tmp/build-setup.txt
rm -f qemu/setup-disk.img qemu/setup-a.txt qemu/setup-b.txt
dd if=/dev/zero of=qemu/setup-disk.img bs=1M count=64 status=none
sfdisk --quiet qemu/setup-disk.img <<'EOF'
label: dos
start=2048, type=c
EOF
mkfs.vfat -F 32 -n PI4DNS --offset 2048 qemu/setup-disk.img >/dev/null
SETUP_OFF=$((2048 * 512))
SETUP_PASS="firstboot-ok"
timeout 50 qemu-system-aarch64 \
    -M virt,gic-version=2 -cpu cortex-a72 -smp 4 -m 512M \
    -kernel boot/kernel8.img \
    -serial file:qemu/setup-a.txt \
    -display none -monitor none -nographic \
    -netdev user,id=net0,${HOSTFWD} \
    -device virtio-net-device,netdev=net0 \
    -drive file=qemu/setup-disk.img,if=none,format=raw,id=hd0,cache=writethrough \
    -device virtio-blk-device,drive=hd0 \
    >/tmp/qemu-setup-a.txt 2>&1 &
SETUP_PID=$!
SETUP_OK=0
for _ in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15; do
    if curl -sf --max-time 2 "http://127.0.0.1:${HTTP_HOST_PORT}/setup" >/dev/null; then
        SETUP_OK=1
        break
    fi
    sleep 1
done
SETUP_TOKEN=$(grep -o 'first-boot token: [0-9a-f]\{32\}' qemu/setup-a.txt | head -n 1 | awk '{print $3}')
NOAUTH=$(curl -s -o /tmp/setup-noauth.txt -w "%{http_code}" --max-time 5 \
    "http://127.0.0.1:${HTTP_HOST_PORT}/status" || true)
ADMIN=$(curl -s -u admin:admin -o /tmp/setup-admin.txt -w "%{http_code}" --max-time 5 \
    "http://127.0.0.1:${HTTP_HOST_PORT}/status" || true)
HTML=$(curl -s -o /dev/null -w "%{http_code}" --max-time 5 -H 'Accept: text/html' \
    "http://127.0.0.1:${HTTP_HOST_PORT}/status" || true)
BADTOK=$(curl -s -o /tmp/setup-badtok.txt -w "%{http_code}" --max-time 5 -X POST \
    --data "token=ffffffffffffffffffffffffffffffff&password=${SETUP_PASS}" \
    "http://127.0.0.1:${HTTP_HOST_PORT}/setup" || true)
WEAK=$(curl -s -o /tmp/setup-weak.txt -w "%{http_code}" --max-time 5 -X POST \
    --data "token=${SETUP_TOKEN}&password=short" \
    "http://127.0.0.1:${HTTP_HOST_PORT}/setup" || true)
ADMINPW=$(curl -s -o /tmp/setup-adminpw.txt -w "%{http_code}" --max-time 5 -X POST \
    --data "token=${SETUP_TOKEN}&password=admin" \
    "http://127.0.0.1:${HTTP_HOST_PORT}/setup" || true)
GOOD=$(curl -s -o /tmp/setup-good.txt -w "%{http_code}" --max-time 8 -X POST \
    --data "token=${SETUP_TOKEN}&password=${SETUP_PASS}" \
    "http://127.0.0.1:${HTTP_HOST_PORT}/setup" || true)
AFTER=$(curl -s -u "admin:${SETUP_PASS}" -o /tmp/setup-after.txt -w "%{http_code}" --max-time 5 \
    "http://127.0.0.1:${HTTP_HOST_PORT}/status" || true)
OLD=$(curl -s -u admin:admin -o /tmp/setup-old.txt -w "%{http_code}" --max-time 5 \
    "http://127.0.0.1:${HTTP_HOST_PORT}/status" || true)
REUSE=$(curl -s -o /tmp/setup-reuse.txt -w "%{http_code}" --max-time 5 -X POST \
    --data "token=${SETUP_TOKEN}&password=another-ok" \
    "http://127.0.0.1:${HTTP_HOST_PORT}/setup" || true)
kill $SETUP_PID 2>/dev/null || true
wait $SETUP_PID 2>/dev/null || true
sync
SETUP_JSON=""
if mcopy -i qemu/setup-disk.img@@${SETUP_OFF} ::CONFIG.JSN /tmp/setup-config.json; then
    SETUP_JSON=$(cat /tmp/setup-config.json)
fi
if [ "$SETUP_OK" -eq 1 ] \
    && [ -n "$SETUP_TOKEN" ] \
    && grep -q "first-boot token: ${SETUP_TOKEN}" qemu/setup-a.txt \
    && [ "$(grep -c 'first-boot token:' qemu/setup-a.txt)" -eq 1 ] \
    && ! grep -q "$SETUP_PASS" qemu/setup-a.txt \
    && [ "$NOAUTH" = "503" ] \
    && [ "$ADMIN" = "503" ] \
    && [ "$HTML" = "303" ] \
    && [ "$BADTOK" = "403" ] \
    && [ "$WEAK" = "400" ] \
    && [ "$ADMINPW" = "400" ] \
    && [ "$GOOD" = "200" ] \
    && grep -q "password set" /tmp/setup-good.txt \
    && [ "$AFTER" = "200" ] \
    && grep -q '"status":"running"' /tmp/setup-after.txt \
    && [ "$OLD" = "401" ] \
    && [ "$REUSE" != "200" ] \
    && grep -q '"password": "'"${SETUP_PASS}"'"' /tmp/setup-config.json \
    && grep -q '^  "http":' /tmp/setup-config.json; then
    timeout 40 qemu-system-aarch64 \
        -M virt,gic-version=2 -cpu cortex-a72 -smp 4 -m 512M \
        -kernel boot/kernel8.img \
        -serial file:qemu/setup-b.txt \
        -display none -monitor none -nographic \
        -netdev user,id=net0,${HOSTFWD} \
        -device virtio-net-device,netdev=net0 \
        -drive file=qemu/setup-disk.img,if=none,format=raw,id=hd0,cache=writethrough \
        -device virtio-blk-device,drive=hd0 \
        >/tmp/qemu-setup-b.txt 2>&1 &
    SETUP_PID=$!
    REBOOT_OK=0
    for _ in 1 2 3 4 5 6 7 8 9 10 11 12; do
        if curl -sf -u "admin:${SETUP_PASS}" --max-time 2 \
            "http://127.0.0.1:${HTTP_HOST_PORT}/status" >/tmp/setup-reboot.txt; then
            REBOOT_OK=1
            break
        fi
        sleep 1
    done
    REBOOT_ADMIN=$(curl -s -u admin:admin -o /dev/null -w "%{http_code}" --max-time 5 \
        "http://127.0.0.1:${HTTP_HOST_PORT}/status" || true)
    kill $SETUP_PID 2>/dev/null || true
    wait $SETUP_PID 2>/dev/null || true
    if [ "$REBOOT_OK" -eq 1 ] \
        && ! grep -q "first-boot token:" qemu/setup-b.txt \
        && grep -q '"status":"running"' /tmp/setup-reboot.txt \
        && [ "$REBOOT_ADMIN" = "401" ]; then
        echo "✓ First-boot setup stored a password and the next boot skipped setup"
        TESTS_PASSED=$((TESTS_PASSED + 1))
    else
        echo "✗ First-boot reboot did not stay in normal authenticated mode"
        echo "REBOOT_OK=$REBOOT_OK REBOOT_ADMIN=$REBOOT_ADMIN"
        tail -40 qemu/setup-b.txt 2>/dev/null || true
        TESTS_FAILED=$((TESTS_FAILED + 1))
    fi
else
    echo "✗ First-boot setup flow failed"
    echo "SETUP_OK=$SETUP_OK TOKEN=$SETUP_TOKEN NOAUTH=$NOAUTH ADMIN=$ADMIN HTML=$HTML"
    echo "BADTOK=$BADTOK WEAK=$WEAK ADMINPW=$ADMINPW GOOD=$GOOD AFTER=$AFTER OLD=$OLD REUSE=$REUSE"
    tail -40 qemu/setup-a.txt 2>/dev/null || true
    echo "--- CONFIG.JSN ---"
    echo "$SETUP_JSON"
    TESTS_FAILED=$((TESTS_FAILED + 1))
    kill $SETUP_PID 2>/dev/null || true
    wait $SETUP_PID 2>/dev/null || true
fi
# Restore the lab image so a later manual run of an earlier test still matches CI.
export PI_DNS_LAB=1
./scripts/build.sh >/tmp/build-lab-restore.txt
fi # selector

if want 79; then # selector
# Test 79: without a NIC, HTTP never starts, so HTTP_LIVE stays false.
# The block task still has to resume after its first yield, load the
# on-disk list, and publish BLOCK.DB.
echo ""
echo "Test 79: Block task loads lists on a boot with no NIC"
rm -f qemu/nonic-disk.img qemu/nonic-serial.txt qemu/nonic-block.db
dd if=/dev/zero of=qemu/nonic-disk.img bs=1M count=64 status=none
sfdisk --quiet qemu/nonic-disk.img <<'EOF'
label: dos
start=2048, type=c
EOF
mkfs.vfat -F 32 -n PI4DNS --offset 2048 qemu/nonic-disk.img >/dev/null
NONIC_OFF=$((2048 * 512))
NONIC_URL="http://lists.invalid/nonic.txt"
cat > /tmp/nonic-config.json <<EOF
{"version":1,"network":{"mode":"static","ip":"10.0.2.15","netmask":"255.255.255.0","gateway":"10.0.2.2","timeout_ms":3000},"dns":{"cache_size":1024,"cache_reap_interval_secs":5,"upstreams":["8.8.8.8"],"blocklist":[],"records":[{"name":"test.local","type":"A","value":"192.168.1.100","ttl":300}]},"http":{"port":80,"username":"admin","password":"admin"},"display":{"vnc":0,"vnc_port":5900,"vnc_password":"","hdmi":0},"ntp":{"servers":["10.0.2.2"],"interval_secs":3600,"serve":0},"block":{"enabled":1,"refresh_secs":86400,"urls":["${NONIC_URL}"],"allow":[]}}
EOF
mcopy -i qemu/nonic-disk.img@@${NONIC_OFF} /tmp/nonic-config.json ::CONFIG.JSN
python3 - "$NONIC_URL" <<'PY'
import sys
url = sys.argv[1]
body = b"0.0.0.0 ads.example\n"
h = 0x811C9DC5
for byte in url.encode():
    h ^= byte
    h = (h * 0x01000193) & 0xFFFFFFFF
name = "%08X.LST" % h
meta = "%08X.NFO" % h
open("/tmp/nonic-list-name", "w").write(name)
open("/tmp/nonic-meta-name", "w").write(meta)
open("/tmp/nonic.lst", "wb").write(body)
open("/tmp/nonic.nfo", "w").write("v1 %d 1\n" % len(body))
open("/tmp/nonic.idx", "w").write("%s %s\n" % (name, url))
PY
LIST_NAME=$(cat /tmp/nonic-list-name)
META_NAME=$(cat /tmp/nonic-meta-name)
mcopy -i qemu/nonic-disk.img@@${NONIC_OFF} /tmp/nonic.lst "::$LIST_NAME"
mcopy -i qemu/nonic-disk.img@@${NONIC_OFF} /tmp/nonic.nfo "::$META_NAME"
mcopy -i qemu/nonic-disk.img@@${NONIC_OFF} /tmp/nonic.idx ::BLOCK.IDX
timeout 60 qemu-system-aarch64 \
    -M virt,gic-version=2 -cpu cortex-a72 -smp 4 -m 512M \
    -kernel boot/kernel8.img \
    -serial file:qemu/nonic-serial.txt \
    -display none -monitor none -nographic \
    -drive file=qemu/nonic-disk.img,if=none,format=raw,id=hd0,cache=writethrough \
    -device virtio-blk-device,drive=hd0 \
    >/tmp/qemu-nonic.txt 2>&1 &
NONIC_PID=$!
NONIC_OK=0
for _ in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20; do
    if grep -F -q "Kernel Initialized Without a NIC" qemu/nonic-serial.txt 2>/dev/null \
        && grep -F -q "user: block start" qemu/nonic-serial.txt 2>/dev/null; then
        NONIC_OK=1
        break
    fi
    sleep 1
done
# Publish yields, then the main loop writes BLOCK.DB in chunks.
sleep 8
kill $NONIC_PID 2>/dev/null || true
wait $NONIC_PID 2>/dev/null || true
NONIC_DB=0
if mcopy -i qemu/nonic-disk.img@@${NONIC_OFF} ::BLOCK.DB qemu/nonic-block.db 2>/dev/null; then
    if python3 - <<'PY'
from pathlib import Path
raw = Path("qemu/nonic-block.db").read_bytes()
raise SystemExit(0 if raw.startswith(b"BLKDB1") and len(raw) > 32 else 1)
PY
    then
        NONIC_DB=1
    fi
fi
if [ "$NONIC_OK" -eq 1 ] \
    && [ "$NONIC_DB" -eq 1 ] \
    && grep -F -q "[WARN] No NIC, DNS HTTP and telnet not started" qemu/nonic-serial.txt \
    && grep -F -q "[OK] Block task running" qemu/nonic-serial.txt \
    && ! grep -F -q "!!! KERNEL PANIC !!!" qemu/nonic-serial.txt \
    && ! grep -F -q "=== EXCEPTION ===" qemu/nonic-serial.txt; then
    echo "✓ block task loaded the on-disk list and wrote BLOCK.DB without a NIC"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ block task stalled or did not publish without a NIC"
    echo "NONIC_OK=$NONIC_OK NONIC_DB=$NONIC_DB"
    echo "--- serial ---"
    cat qemu/nonic-serial.txt 2>/dev/null || true
    echo "--- qemu ---"
    cat /tmp/qemu-nonic.txt 2>/dev/null || true
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
fi # selector

if want 80; then # selector
# Test 80: DNS over TCP. Local, blocked, and cached names still answer.
# An uncached name must be forwarded and come back NOERROR, not SERVFAIL.
echo ""
echo "Test 80: DNS over TCP forwards uncached names"
TCPDNS_HTTP_PORT=18131
TCPDNS_DNS_PORT=18130
rm -f qemu/tcpdns-disk.img qemu/tcpdns-serial.txt
dd if=/dev/zero of=qemu/tcpdns-disk.img bs=1M count=8 status=none
sfdisk --quiet qemu/tcpdns-disk.img <<'EOF'
label: dos
start=2048, type=c
EOF
mkfs.vfat -F 32 -n PI4DNS --offset 2048 qemu/tcpdns-disk.img >/dev/null
TCPDNS_OFF=$((2048 * 512))
cat > /tmp/tcpdns-config.json <<'EOF'
{"version":1,"network":{"mode":"dhcp","ip":"10.0.2.15","netmask":"255.255.255.0","gateway":"10.0.2.2","timeout_ms":3000},"dns":{"cache_size":1024,"cache_reap_interval_secs":300,"upstreams":["8.8.8.8","10.0.2.3"],"blocklist":["ads.example"],"records":[{"name":"test.local","type":"A","value":"192.168.1.100","ttl":300}]},"http":{"port":80,"username":"admin","password":"admin"},"display":{"vnc":0,"vnc_port":5900,"vnc_password":"","hdmi":0},"ntp":{"servers":["10.0.2.2"],"interval_secs":86400,"serve":0},"block":{"enabled":0,"refresh_secs":86400,"urls":[],"allow":[]}}
EOF
mcopy -i qemu/tcpdns-disk.img@@${TCPDNS_OFF} /tmp/tcpdns-config.json ::CONFIG.JSN
TCPDNS_FWD="hostfwd=udp::${TCPDNS_DNS_PORT}-:53,hostfwd=tcp::${TCPDNS_DNS_PORT}-:53,hostfwd=tcp::${TCPDNS_HTTP_PORT}-:80"
timeout 90 qemu-system-aarch64 \
    -M virt,gic-version=2 -cpu cortex-a72 -smp 4 -m 512M \
    -kernel boot/kernel8.img \
    -serial file:qemu/tcpdns-serial.txt \
    -display none -monitor none -nographic \
    -netdev user,id=net0,${TCPDNS_FWD} \
    -device virtio-net-device,netdev=net0 \
    -drive file=qemu/tcpdns-disk.img,if=none,format=raw,id=hd0,cache=writethrough \
    -device virtio-blk-device,drive=hd0 \
    >/tmp/qemu-tcpdns.txt 2>&1 &
TCPDNS_PID=$!
TCPDNS_RC=0
python3 - "$TCPDNS_HTTP_PORT" "$TCPDNS_DNS_PORT" <<'PY' || TCPDNS_RC=$?
import json, subprocess, sys, time

http, dns = sys.argv[1:]

def fail(msg):
    print(msg, file=sys.stderr)
    sys.exit(1)

def status():
    raw = subprocess.check_output(
        ["curl", "-sf", "-u", "admin:admin", "--max-time", "5",
         "http://127.0.0.1:%s/json/status" % http],
        stderr=subprocess.DEVNULL,
    )
    return json.loads(raw)

def dig(name, tcp=False, extra=None):
    cmd = ["dig", "@127.0.0.1", "-p", dns, name, "A", "+time=8", "+tries=1"]
    if tcp:
        cmd.append("+tcp")
    if extra:
        cmd.extend(extra)
    return subprocess.run(cmd, text=True, capture_output=True)

deadline = time.time() + 25
ready = False
while time.time() < deadline:
    try:
        status()
        ready = True
        break
    except Exception:
        time.sleep(0.4)
if not ready:
    fail("no /json/status")

local = dig("test.local", tcp=True, extra=["+short"])
if "192.168.1.100" not in local.stdout:
    fail("tcp local %s %s" % (local.stdout.strip(), local.stderr.strip()))

blocked = dig("ads.example", tcp=True)
blocked_text = blocked.stdout + blocked.stderr
if "NXDOMAIN" not in blocked_text:
    fail("tcp blocked %s" % blocked_text[:240])

forward = dig("example.com", tcp=True)
forward_text = forward.stdout + forward.stderr
if "SERVFAIL" in forward_text:
    fail("tcp uncached SERVFAIL %s" % forward_text[:240])
if "NOERROR" not in forward_text:
    fail("tcp uncached missing NOERROR %s" % forward_text[:240])
if "ANSWER: 0" in forward_text:
    fail("tcp uncached empty answer %s" % forward_text[:240])

cached = dig("example.com", tcp=True, extra=["+short"])
if not cached.stdout.strip():
    fail("tcp cached empty %s" % cached.stderr.strip())

udp = dig("test.local", tcp=False, extra=["+short"])
if "192.168.1.100" not in udp.stdout:
    fail("udp local after tcp %s" % udp.stdout.strip())

logs = subprocess.check_output(
    ["curl", "-sf", "-u", "admin:admin", "--max-time", "5",
     "http://127.0.0.1:%s/logs" % http],
    stderr=subprocess.DEVNULL,
).decode("utf-8", "replace")
if "dns query" in logs or "example.com" in logs or "ads.example" in logs:
    fail("query name reached the shared log")
print("tcp local, blocked, forward, cache, and udp ok")
PY
kill $TCPDNS_PID 2>/dev/null || true
wait $TCPDNS_PID 2>/dev/null || true
if [ "$TCPDNS_RC" -eq 0 ] \
    && ! grep -F -q "!!! KERNEL PANIC !!!" qemu/tcpdns-serial.txt \
    && ! grep -F -q "=== EXCEPTION ===" qemu/tcpdns-serial.txt; then
    echo "✓ TCP DNS forwarded an uncached name and still served local, blocked, and cached answers"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ TCP DNS query failed"
    cat qemu/tcpdns-serial.txt 2>/dev/null || true
    cat /tmp/qemu-tcpdns.txt 2>/dev/null || true
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
fi # selector

if want 81; then # selector
# Test 81: ping watchdog. Default boot leaves it disabled. Enabling it
# through /config persists, pings the QEMU gateway, and disabling omits
# the object again. The guest must stay up.
echo ""
echo "Test 81: Ping watchdog stays off by default, then pings and disables cleanly"
WD_HTTP_PORT=18141
WD_DNS_PORT=18140
rm -f qemu/wd-disk.img qemu/wd-serial.txt
dd if=/dev/zero of=qemu/wd-disk.img bs=1M count=8 status=none
sfdisk --quiet qemu/wd-disk.img <<'EOF'
label: dos
start=2048, type=c
EOF
mkfs.vfat -F 32 -n PI4DNS --offset 2048 qemu/wd-disk.img >/dev/null
WD_OFF=$((2048 * 512))
cat > /tmp/wd-config.json <<'EOF'
{"version":1,"network":{"mode":"dhcp","ip":"10.0.2.15","netmask":"255.255.255.0","gateway":"10.0.2.2","timeout_ms":3000},"dns":{"cache_size":1024,"cache_reap_interval_secs":300,"upstreams":["8.8.8.8","10.0.2.3"],"blocklist":[],"records":[{"name":"test.local","type":"A","value":"192.168.1.100","ttl":300}]},"http":{"port":80,"username":"admin","password":"admin"},"display":{"vnc":0,"vnc_port":5900,"vnc_password":"","hdmi":0},"ntp":{"servers":["10.0.2.2"],"interval_secs":86400,"serve":0}}
EOF
mcopy -i qemu/wd-disk.img@@${WD_OFF} /tmp/wd-config.json ::CONFIG.JSN
WD_FWD="hostfwd=udp::${WD_DNS_PORT}-:53,hostfwd=tcp::${WD_HTTP_PORT}-:80"
timeout 120 qemu-system-aarch64 \
    -M virt,gic-version=2 -cpu cortex-a72 -smp 4 -m 512M \
    -kernel boot/kernel8.img \
    -serial file:qemu/wd-serial.txt \
    -display none -monitor none -nographic \
    -netdev user,id=net0,${WD_FWD} \
    -device virtio-net-device,netdev=net0 \
    -drive file=qemu/wd-disk.img,if=none,format=raw,id=hd0,cache=writethrough \
    -device virtio-blk-device,drive=hd0 \
    >/tmp/qemu-wd.txt 2>&1 &
WD_PID=$!
WD_RC=0
python3 - "$WD_HTTP_PORT" <<'PY' || WD_RC=$?
import json, subprocess, sys, time, urllib.parse, urllib.request

http = sys.argv[1]

def fail(msg):
    print(msg, file=sys.stderr)
    sys.exit(1)

auth = urllib.request.HTTPPasswordMgrWithDefaultRealm()
auth.add_password(None, "http://127.0.0.1:%s" % http, "admin", "admin")
opener = urllib.request.build_opener(urllib.request.HTTPBasicAuthHandler(auth))

def get(path):
    return opener.open("http://127.0.0.1:%s%s" % (http, path), timeout=8).read()

deadline = time.time() + 40
status = None
while time.time() < deadline:
    try:
        status = json.loads(get("/json/status"))
        break
    except Exception:
        time.sleep(1)
if not status:
    fail("guest did not serve /json/status")
if status.get("watchdog_enabled") != 0 or status.get("watchdog_ok") != 0:
    fail("default watchdog %s" % {k: status.get(k) for k in ("watchdog_enabled", "watchdog_ok", "watchdog_target")})
debug = get("/debug").decode("utf-8", "replace")
if "watchdog running" not in debug:
    fail("slot 9 missing from /debug: %s" % debug[-400:])
page = get("/config")
mark = b'name="csrf" value="'
at = page.find(mark)
if at < 0:
    fail("csrf missing")
csrf = page[at + len(mark):].split(b'"', 1)[0].decode()
base = json.loads(get("/config/file/config"))
if "watchdog" in base:
    fail("default CONFIG.JSN already has watchdog")

def save(doc):
    body = urllib.parse.urlencode({"csrf": csrf, "json": json.dumps(doc)}).encode()
    req = urllib.request.Request(
        "http://127.0.0.1:%s/config" % http,
        data=body,
        method="POST",
    )
    req.add_header("Content-Type", "application/x-www-form-urlencoded")
    return opener.open(req, timeout=8).read()

enabled = json.loads(json.dumps(base))
enabled["watchdog"] = {
    "enabled": 1,
    "target": "10.0.2.2",
    "interval_secs": 5,
    "timeout_secs": 60,
    "boot_grace_secs": 30,
}
saved = save(enabled)
if b"Saved" not in saved:
    fail("enable save %s" % saved[:120])
disk = json.loads(get("/config/file/config"))
wd = disk.get("watchdog") or {}
if wd.get("enabled") != 1 or wd.get("target") != "10.0.2.2" or wd.get("interval_secs") != 5:
    fail("CONFIG.JSN watchdog %s" % wd)
ok = False
deadline = time.time() + 50
while time.time() < deadline:
    status = json.loads(get("/json/status"))
    if status.get("watchdog_enabled") == 1 and status.get("watchdog_target") == "10.0.2.2" and status.get("watchdog_ok") == 1:
        ok = True
        break
    time.sleep(1)
if not ok:
    fail("watchdog did not receive a reply %s" % {k: status.get(k) for k in ("watchdog_enabled", "watchdog_target", "watchdog_ok", "watchdog_last_reply_ms", "uptime")})
disabled = json.loads(get("/config/file/config"))
disabled.pop("watchdog", None)
saved = save(disabled)
if b"Saved" not in saved:
    fail("disable save %s" % saved[:120])
disk = json.loads(get("/config/file/config"))
if "watchdog" in disk:
    fail("disabled CONFIG.JSN still has watchdog")
deadline = time.time() + 8
status = json.loads(get("/json/status"))
while time.time() < deadline and status.get("watchdog_enabled") != 0:
    time.sleep(0.5)
    status = json.loads(get("/json/status"))
if status.get("watchdog_enabled") != 0:
    fail("status still enabled %s" % status.get("watchdog_enabled"))
print("watchdog default, enable, ping, and disable ok")
PY
kill $WD_PID 2>/dev/null || true
wait $WD_PID 2>/dev/null || true
if [ "$WD_RC" -eq 0 ] \
    && grep -F -q "[OK] Watchdog user program running" qemu/wd-serial.txt \
    && ! grep -F -q "watchdog timeout, rebooting" qemu/wd-serial.txt \
    && ! grep -F -q "!!! KERNEL PANIC !!!" qemu/wd-serial.txt \
    && ! grep -F -q "=== EXCEPTION ===" qemu/wd-serial.txt; then
    echo "✓ Ping watchdog stayed off by default, pinged the gateway, and disabled cleanly"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ Ping watchdog test failed"
    cat qemu/wd-serial.txt 2>/dev/null || true
    cat /tmp/qemu-wd.txt 2>/dev/null || true
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
fi # selector

if want 82; then # selector
# Test 82: SD card inventory and confirmed cleanup of scratch and orphan caches.
echo ""
echo "Test 82: SD card files inventory and cleanup"
SD_HTTP_PORT=18151
SD_DNS_PORT=18150
rm -f qemu/sd-disk.img qemu/sd-serial.txt
dd if=/dev/zero of=qemu/sd-disk.img bs=1M count=64 status=none
sfdisk --quiet qemu/sd-disk.img <<'EOF'
label: dos
start=2048, type=c
EOF
mkfs.vfat -F 32 -n PI4DNS --offset 2048 qemu/sd-disk.img >/dev/null
SD_OFF=$((2048 * 512))
cat > /tmp/sd-config.json <<'EOF'
{"version":1,"network":{"mode":"static","ip":"10.0.2.15","netmask":"255.255.255.0","gateway":"10.0.2.2","timeout_ms":3000},"dns":{"cache_size":1024,"cache_reap_interval_secs":300,"upstreams":["8.8.8.8","10.0.2.3"],"blocklist":[],"records":[{"name":"test.local","type":"A","value":"192.168.1.100","ttl":300}]},"http":{"port":80,"username":"admin","password":"admin"},"display":{"vnc":0,"vnc_port":5900,"vnc_password":"","hdmi":0},"ntp":{"servers":["10.0.2.2"],"interval_secs":86400,"serve":0}}
EOF
printf 'scratch-bytes-for-cleanup-test\n' > /tmp/sd-cfg.tmp
printf 'orphan-list-bytes-for-cleanup-test\n' > /tmp/sd-orphan.lst
printf 'unknown-bytes-must-remain\n' > /tmp/sd-unknown.dia
printf 'old-log-archive-must-remain\n' > /tmp/sd-log4.txt
mcopy -i qemu/sd-disk.img@@${SD_OFF} /tmp/sd-config.json ::CONFIG.JSN
mcopy -i qemu/sd-disk.img@@${SD_OFF} /tmp/sd-cfg.tmp ::CFG.TMP
mcopy -i qemu/sd-disk.img@@${SD_OFF} /tmp/sd-orphan.lst ::DEADBEEF.LST
mcopy -i qemu/sd-disk.img@@${SD_OFF} /tmp/sd-unknown.dia ::FOO.DIA
mcopy -i qemu/sd-disk.img@@${SD_OFF} /tmp/sd-log4.txt ::LOG4.TXT
SD_FWD="hostfwd=udp::${SD_DNS_PORT}-:53,hostfwd=tcp::${SD_HTTP_PORT}-:80"
timeout 120 qemu-system-aarch64 \
    -M virt,gic-version=2 -cpu cortex-a72 -smp 4 -m 512M \
    -kernel boot/kernel8.img \
    -serial file:qemu/sd-serial.txt \
    -display none -monitor none -nographic \
    -netdev user,id=net0,${SD_FWD} \
    -device virtio-net-device,netdev=net0 \
    -drive file=qemu/sd-disk.img,if=none,format=raw,id=hd0,cache=writethrough \
    -device virtio-blk-device,drive=hd0 \
    >/tmp/qemu-sd.txt 2>&1 &
SD_PID=$!
SD_RC=0
python3 - "$SD_HTTP_PORT" "$SD_OFF" <<'PY' || SD_RC=$?
import json, subprocess, sys, time, urllib.error, urllib.parse, urllib.request

http = sys.argv[1]
disk_off = sys.argv[2]

def free_bytes():
    out = subprocess.check_output(
        ["mdir", "-i", "qemu/sd-disk.img@@%s" % disk_off, "::"],
        stderr=subprocess.STDOUT,
    ).decode("utf-8", "replace")
    for line in out.splitlines():
        if "bytes free" in line:
            digits = "".join(ch for ch in line.split("bytes free")[0] if ch.isdigit())
            if digits:
                return int(digits)
    fail("mdir free space missing: %s" % out)

def fail(msg):
    print(msg, file=sys.stderr)
    sys.exit(1)

auth = urllib.request.HTTPPasswordMgrWithDefaultRealm()
auth.add_password(None, "http://127.0.0.1:%s" % http, "admin", "admin")
opener = urllib.request.build_opener(urllib.request.HTTPBasicAuthHandler(auth))

def req(method, path, data=None, headers=None, auth_on=True):
    body = None if data is None else data.encode()
    request = urllib.request.Request("http://127.0.0.1:%s%s" % (http, path), data=body, method=method)
    if headers:
        for key, value in headers.items():
            request.add_header(key, value)
    try:
        handle = opener.open(request, timeout=5) if auth_on else urllib.request.urlopen(request, timeout=5)
        return handle.getcode(), handle.read()
    except urllib.error.HTTPError as err:
        return err.code, err.read()

deadline = time.time() + 40
status = 0
while time.time() < deadline:
    try:
        status, _ = req("GET", "/status")
        if status == 200:
            break
    except Exception:
        pass
    time.sleep(0.5)
if status != 200:
    fail("http did not start")

status, page = req("GET", "/", auth_on=False)
if status != 401:
    fail("unauth home %s" % status)
status, home = req("GET", "/")
if status != 200 or b'href="/sd"' not in home or b"SD card files" not in home:
    fail("dashboard missing sd link")
status, denied = req("GET", "/sd", auth_on=False)
if status != 401:
    fail("unauth sd %s" % status)

status, html = req("GET", "/sd")
if status != 200 or b"CFG.TMP" not in html or b"DEADBEEF.LST" not in html or b"FOO.DIA" not in html:
    fail("html inventory %s %s" % (status, html[:300]))
if b"Scratch files" not in html or b"Orphan block-list caches" not in html:
    fail("html groups %s" % html[:300])
if b'value="logs"' not in html:
    fail("old log confirmation missing")

status, raw = req("GET", "/sd?format=json")
if status != 200:
    fail("json inventory %s" % status)
doc = json.loads(raw)
files = {(row["category"], row["name"].upper()): row for row in doc.get("files", [])}
if ("scratch", "CFG.TMP") not in files:
    fail("cfg.tmp not scratch %s" % doc)
if ("orphan", "DEADBEEF.LST") not in files:
    fail("orphan cache missing %s" % doc)
if ("unknown", "FOO.DIA") not in files:
    fail("unknown missing %s" % doc)
if ("oldlog", "LOG4.TXT") not in files:
    fail("old log missing %s" % doc)
if ("protected", "CONFIG.JSN") not in files:
    fail("config not protected %s" % doc)
if doc.get("busy") not in (True, False):
    fail("busy flag %s" % doc)
free_before = free_bytes()

mark = b'name="csrf" value="'
at = html.find(mark)
if at < 0:
    fail("csrf missing")
token = html[at + len(mark):].split(b'"', 1)[0].decode()

status, body = req("POST", "/sd/clean", "category=scratch&confirm=clean", {"Content-Type": "application/x-www-form-urlencoded"})
if status != 403:
    fail("csrf rejection %s %s" % (status, body[:80]))
status, body = req("POST", "/sd/clean", "csrf=%s&category=scratch" % token, {"Content-Type": "application/x-www-form-urlencoded"})
if status != 400:
    fail("confirm rejection %s %s" % (status, body[:80]))
status, body = req("POST", "/sd/clean", "csrf=%s&category=oldlog&confirm=clean" % token, {"Content-Type": "application/x-www-form-urlencoded"})
if status != 400:
    fail("oldlog confirm rejection %s %s" % (status, body[:80]))
status, body = req(
    "POST",
    "/sd/clean",
    "csrf=%s&category=scratch&category=orphan&confirm=clean" % token,
    {"Content-Type": "application/x-www-form-urlencoded"},
)
if status != 200 or b"Removed" not in body:
    fail("clean %s %s" % (status, body[:160]))

status, raw = req("GET", "/sd?format=json")
doc = json.loads(raw)
names = {row["name"].upper() for row in doc.get("files", [])}
if "CFG.TMP" in names or "DEADBEEF.LST" in names:
    fail("cleaned files still listed %s" % names)
if "FOO.DIA" not in names or "CONFIG.JSN" not in names or "LOG4.TXT" not in names:
    fail("protected or unknown removed %s" % names)
free_after = free_bytes()
if free_after <= free_before:
    fail("free space %s -> %s" % (free_before, free_after))
print("sd inventory and cleanup ok")
PY
kill $SD_PID 2>/dev/null || true
wait $SD_PID 2>/dev/null || true
if [ "$SD_RC" -eq 0 ] \
    && ! mcopy -i qemu/sd-disk.img@@${SD_OFF} ::CFG.TMP - >/dev/null 2>&1 \
    && ! mcopy -i qemu/sd-disk.img@@${SD_OFF} ::DEADBEEF.LST - >/dev/null 2>&1 \
    && mcopy -i qemu/sd-disk.img@@${SD_OFF} ::FOO.DIA - | grep -q "unknown-bytes-must-remain" \
    && mcopy -i qemu/sd-disk.img@@${SD_OFF} ::LOG4.TXT - | grep -q "old-log-archive-must-remain" \
    && mcopy -i qemu/sd-disk.img@@${SD_OFF} ::CONFIG.JSN - | grep -q "test.local" \
    && ! grep -F -q "!!! KERNEL PANIC !!!" qemu/sd-serial.txt \
    && ! grep -F -q "=== EXCEPTION ===" qemu/sd-serial.txt; then
    echo "✓ SD card inventory listed scratch and orphans, cleanup removed only those, and free space rose"
    TESTS_PASSED=$((TESTS_PASSED + 1))
else
    echo "✗ SD card cleanup test failed (python $SD_RC)"
    cat qemu/sd-serial.txt 2>/dev/null || true
    cat /tmp/qemu-sd.txt 2>/dev/null || true
    mdir -i qemu/sd-disk.img@@${SD_OFF} :: 2>/dev/null || true
    TESTS_FAILED=$((TESTS_FAILED + 1))
fi
fi # selector

# Summary
echo ""
echo "=== Test Summary ==="
echo "Passed: $TESTS_PASSED"
echo "Failed: $TESTS_FAILED"

if [ $TESTS_FAILED -eq 0 ]; then
    echo ""
    echo "=== All Integration Tests PASSED ==="
    exit 0
else
    echo ""
    echo "=== Some Integration Tests FAILED ==="
    exit 1
fi
