# Testing Guide

This document describes the testing infrastructure and procedures for the Pi4 DNS Server kernel.

## Test Hierarchy

### 1. Unit Tests (Host-side, `cargo test --lib`)

Protocol and logic layers with full `std` support:

#### DNS Protocol (`dns-protocol`)
- **Packet parsing**: Standard queries, responses, multiple questions
- **Packet building**: Response construction, header flags
- **Name compression**: Pointer encoding/decoding, suffix sharing
- **Record types**: A, AAAA, CNAME, PTR, NS, MX, TXT

Run: `cargo test -p dns-protocol`

#### HTTP Server (`http-server`)
- **Request parsing**: GET, POST, PUT, DELETE methods
- **Response building**: Status codes, headers, body
- **Basic auth**: Base64 decoding, credential extraction

Run: `cargo test -p http-server`

#### DNS Cache (`dns-cache`)
- **Insert and retrieval**: Key-value lookups
- **TTL expiration**: Time-based invalidation
- **Eviction**: LRU-style oldest-first removal

Run: `cargo test -p dns-cache`

#### Config (`config`)
- **Parsing**: versioned JSON schema

Run: `cargo test -p config`

All together: `cargo test --lib`

### 2. QEMU integration tests

`./scripts/test-integration.sh` is the suite. What it covers is in `ARCHITECTURE.md` (Version, build, and tests).

Pass test numbers or a group name to run a subset (`./scripts/test-integration.sh 57`, `./scripts/test-integration.sh block`). `./scripts/test-integration.sh --list` prints the numbers and groups. With no arguments the script runs the full suite, which is what CI runs. The numbers are 1–31 and 52–81. The `block` group includes test 79.

#### Pi 5 stage

QEMU has no Pi 5 machine. The integration script still:

- builds `board-pi5` and checks that `_start` is `0xffff000000200000`, that `boot/pi5/kernel_2712.img` exists, and that `config.txt` names that image and `kernel_address=0x200000`
- boots `boot/kernel8.img` (the virt image, not the Pi 5 image) with `-M virt,gic-version=2 -cpu cortex-a76 -smp 4` and expects the MMU line, EL1, four cores, and `DNS Server ready`

That A76 boot runs shared code only. It does not run `kernel/src/board/pi5`. A pass does not change the numbered virt results. A failure fails the suite. The raspi4b stage is unchanged and still skips when the QEMU binary has no `raspi4b` machine.

Not covered by any test: Pi 5 UART, GIC-400, SDHCI, PSCI over SMC, DRAM above 4 GiB, and RP1/PCIe. Those need hardware.

### 3. Hardware Testing (Raspberry Pi 4)

**Required**:
- Raspberry Pi 4 with SD card
- USB-to-TTL serial adapter (115200 baud)
- Ethernet connection
- Firmware files (start4.elf, fixup4.dat)

**Procedure**:

1. **Prepare SD card**:
   ```bash
   # Format as FAT32
   # Copy firmware + config.txt + kernel8.img
   ```

2. **Connect serial console**:
   - Pin 6 (GND)
   - Pin 8 (TXD) → Adapter RX
   - Pin 10 (RXD) → Adapter TX
   - `screen /dev/ttyUSB0 115200`

3. **Power on** and observe boot messages

4. **Test network**:
   ```bash
   # From another machine on the same network
   dig @<pi-ip> example.com
   curl http://<pi-ip>/ -u admin:admin
   ```

**What requires hardware**:
- ✅ Real GENET Ethernet driver testing
- ✅ EMMC2 SD card operations
- ✅ GIC-400 interrupt handling
- ✅ Production performance metrics
- ✅ Power and thermal behavior

**What can be tested in QEMU**:
- ✅ Boot and initialization
- ⚠️  Network stack (with virtio-net)
- ⚠️  DNS protocol handling (with virtio-net)
- ⚠️  HTTP server (with virtio-net)
- ❌ GENET driver
- ⚠️  raspi4b legacy SDHCI FAT fallback (test 27). EMMC2 still needs hardware
- ❌ Real-world load

## Continuous Integration

`.github/workflows/ci.yml` runs on every push:

1. **Unit tests**: All library crates
2. **Kernel build**: Cross-compile to AArch64
3. **Integration tests**: Boot in QEMU

## Adding New Tests

### Adding a Unit Test

```rust
// In protocol crate (e.g., dns-protocol/src/lib.rs)
#[cfg(test)]
mod tests {
    use super::*;
    
    #[test]
    fn test_new_feature() {
        // Test with full std support
        let result = my_function();
        assert_eq!(result, expected);
    }
}
```

### Adding an Integration Test

In `scripts/test-integration.sh`, add the number to `ALL_TESTS` and `SUITE_ORDER`, a `test_title` line, and an `if want` body (`if need` when it shares another test's guest). CI runs `./scripts/test-integration.sh` with no arguments.

### Adding a Hardware Test

Document in this file under "Hardware Testing (Raspberry Pi 4)" with:
- Required setup
- Step-by-step procedure
- Expected output
- Known issues

## Troubleshooting

### Unit tests fail
- Check that all dependencies have `std` feature enabled
- Verify `#[cfg(test)]` guards are correct
- Run `cargo clean` and retry

### Kernel build fails
- Ensure `aarch64-unknown-none` target is installed
- Check that the board link script is `kernel/src/board/virt/link.ld` or `kernel/src/board/pi4/link.ld`
- Verify no `std` usage in kernel code

### Hardware doesn't boot
- Verify firmware files are correct versions
- Check SD card formatting (FAT32)
- Confirm serial console settings (115200, 8N1)
- Ensure `arm_64bit=1` in config.txt
