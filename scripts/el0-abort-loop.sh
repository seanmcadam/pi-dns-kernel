#!/bin/bash
# Optional lab check. Not part of CI.
#
# Repeat the test 59 DNS load and fail if the serial log shows an EL1
# instruction abort. Build the lab virt image first:
#
#   PI_DNS_LAB=1 ./scripts/build.sh
#   ./scripts/el0-abort-loop.sh 32
#
# Args: iteration count (default 32). Uses -smp 4, 20 qps, seed 59.

set -u
cd "$(dirname "$0")/.."

N="${1:-32}"
IMG="${IMG:-boot/kernel8.img}"
DNS_PORT="${DNS_HOST_PORT:-15353}"
HTTP_PORT="${HTTP_HOST_PORT:-8080}"
if [ ! -f "$IMG" ]; then
    echo "missing $IMG" >&2
    exit 1
fi

out="${OUT:-/tmp/el0-abort-loop}"
mkdir -p "$out"
fail=0
i=1
while [ "$i" -le "$N" ]; do
    ser="$out/serial-$i.txt"
    rm -f "$ser"
    qemu-system-aarch64 \
        -M virt,gic-version=2 \
        -cpu cortex-a72 \
        -smp 4 \
        -m 512M \
        -kernel "$IMG" \
        -serial file:"$ser" \
        -display none \
        -netdev user,id=net0,hostfwd=udp::${DNS_PORT}-:53,hostfwd=tcp::${HTTP_PORT}-:80 \
        -device virtio-net-device,netdev=net0 \
        >/tmp/el0-abort-qemu.txt 2>&1 &
    qpid=$!
    ready=0
    w=0
    while [ "$w" -lt 40 ]; do
        if grep -q "DNS server listening" "$ser" 2>/dev/null; then
            ready=1
            break
        fi
        if ! kill -0 "$qpid" 2>/dev/null; then
            break
        fi
        sleep 0.5
        w=$((w + 1))
    done
    rc=0
    if [ "$ready" = 1 ]; then
        python3 scripts/dns_stress.py \
            --server 127.0.0.1 \
            --port "$DNS_PORT" \
            --http-port "$HTTP_PORT" \
            --duration 24 \
            --qps 20 \
            --timeout 2 \
            --a-only \
            --fail-local-loss 5 \
            --max-p99 400 \
            --max-busy-ratio 0.75 \
            --irq-moves \
            --seed 59 \
            >"$out/stress-$i.txt" 2>&1 || rc=$?
    else
        echo "iter $i: guest was not ready" >&2
        rc=99
    fi
    sleep 0.5
    kill "$qpid" 2>/dev/null || true
    wait "$qpid" 2>/dev/null || true
    if grep -q "=== EXCEPTION ===" "$ser" \
        || grep -q "crash reset" "$ser" \
        || grep -q "EC=0x21" "$ser" \
        || grep -q "ec=21" "$ser"
    then
        echo "iter $i: EC 0x21 or kernel exception in $ser" >&2
        fail=$((fail + 1))
    elif [ "$rc" -ne 0 ]; then
        echo "iter $i: QEMU run failed with exit $rc (guest not ready or stress tool failed)" >&2
        fail=$((fail + 1))
    else
        echo "iter $i: ok"
    fi
    i=$((i + 1))
done

if [ "$fail" -ne 0 ]; then
    echo "$fail/$N runs failed" >&2
    exit 1
fi
echo "$N/$N runs had no EC 0x21 abort"
exit 0
