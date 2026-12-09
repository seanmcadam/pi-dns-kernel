# Native HDMI bring-up

`display.hdmi_warm_native` is a Pi 4 warm-handover key. It is omitted
when it is 0. Values outside 0..=2 are rejected.

- 0 is the firmware path. Nothing in this document runs.
- 1 waits until hot-plug is stable, reads the EDID, and logs the modeset
  plan Linux vc4 would use. It does not program clocks, the PHY, the
  pixel valve, or the HVS, and it does not allocate a framebuffer.
- 2 does the same log, then applies the plan so HDMI1 scans our
  framebuffer. A failure logs the step and leaves the firmware path to
  run. Cold boot, Pi 5, and virt are unchanged. When the apply returns
  ok and the late `b` sample shows channel 0 in RUN (both
  `SCALER_DISPSTAT0` reads have bits 31:30 equal to 2, and the line
  counter differs), that sample is the authority for `/status`:
  `hdmi_state` is `up` and `hdmi_mode` is the width and height the
  apply measured. A failed apply, or a `b` sample that is not RUN,
  leaves the firmware probe in charge. The refresh is not a status
  field.

The legacy warm path normally stops on the first high. With the key set
to 1 or 2 it waits for the same three highs as the re-bring-up and
firmware paths (`display.hdmi_hpd_wait_ms`).

## What is logged

Each line is at most 80 bytes:

```
hdmi native edid ok=<0|1> csum=<ok|bad|miss|none> <w>x<h>@<hz> pclk=<khz>
hdmi native plan n=<writes> hash=<crc32>
hdmi native apply ok=<0|1> step=<name> ms=<elapsed>
hdmi native verify sch=<8 hex> phy=<8 hex> pv=<8 hex> ds=<8 hex>
hdmi sc <a|b> dc=<8 hex> ds=<8 hex>/<8 hex> dl=<8 hex>
hdmi sc <a|b> pv=<8 hex> sch=<8 hex|held> phy=<8 hex|held> hpd=<8 hex|held> clk=<hz>
hdmi sc dlist fb=<8 hex> pitch=<bytes> w0=<8 hex> end=<8 hex>
```

Key 1 logs the first two lines. Key 2 logs the first four when the apply
gets far enough to turn the HSM clock on. A failure before that clock
omits the verify line and prints `held` for the scheduler, PHY, and
hot-plug: `vc4_hdmi_runtime_resume` will not touch the HDMI block while
that clock reads as zero, because the read can stall the CPU. Scan
lines are logged only after the HVS bind step has been reached. A
failure before that, including a core clock that reads back as 0, logs
none of them. `a` is taken when apply returns. The late slots then
read `hdmi sc b pending`. The main-loop poll fills the `b` lines once
500 ms have passed. It does not spin. `ds` is two `SCALER_DISPSTAT0`
reads 1 ms apart, so a channel in RUN shows the line counter move.
That wait stops at 1 ms.
`dc` is `SCALER_DISPCTRL`, `dl` is `SCALER_DISPLIST0`, `pv` is
`PV_STAT`, `sch` is `HDMI_SCHEDULER_CONTROL`, `phy` is the PHY reset
register, `hpd` is `HDMI_HOTPLUG`, and `clk` is firmware clock 4 read
back. The dlist line is the nine-word list at `dl`: word 0, the
framebuffer pointer, the pitch word, and the end marker.

`csum=bad` means a present block failed its checksum. The preferred
detailed timing is still used when the header matches and the blanking
covers the sync. `miss` means the mailbox read failed. `none` means no
port had hot-plug. The plan hash is the CRC-32 of the plan for
framebuffer address 0, so it stays comparable to stage 1. The applied
list uses the bus address below. For the captured 1920x1080@60 EDID the
stage-1 lines are:

```
hdmi native edid ok=1 csum=ok 1920x1080@60 pclk=148500
hdmi native plan n=89 hash=913732d4
```

On success the apply line is `hdmi native apply ok=1 step=done ms=<n>`.
The verify line reads HDMI1 `HDMI_SCHEDULER_CONTROL`, PHY reset,
pixelvalve-4 `PV_CONTROL`, and HVS `SCALER_DISPSTAT0`. The capture's
steady values are scheduler `000cb00b`, PHY reset `00000030`,
`PV_CONTROL` `00107001`, and `DISPSTAT0` `a014014d`. Scheduler bit 5
and `PV_CONTROL` bit 1 (`FIFO_CLR`) are written and are not steady in
the capture. `DISPSTAT0` counts lines, so only the mode field is stable.

`step` on failure is `edid`, `miss`, `fit`, `fb`, `plan`, `core`,
`bind`, `dlist`, `hvs`, `clock`, `scram`, `resume`, `phy`, `timing`,
`pv`, `pven`, `csc`, `viden`, `vid`, `mode`, `active`, `pkt`, `fifo`,
or `fill`. `dlist` is also the display-list SRAM check: every stored
word except the two `0xc0c0c0c0` context placeholders must read back.
`core` means firmware clock 4 read back as 0.

## The plan

The target is HDMI1, pixelvalve-4, and HVS channel 0 (the first channel
`vc4_atomic_check` gives pixelvalve-4 when it is the only output). The
ordered writes follow rpi-6.12.y `vc4_hdmi.c`, `vc4_hdmi_phy.c`,
`vc4_crtc.c`, `vc4_hvs.c`, and `vc4_plane.c`:

- Mailbox clock 13 (`RPI_FIRMWARE_M2MC_CLK_ID`, the DT "hdmi" clock) at
  `max(120 MHz, tmds/100*101)`. Clock 14 (`RPI_FIRMWARE_PIXEL_BVB_CLK_ID`)
  at 75 MHz for 148.5 MHz and below. `fw-clk-pixel` and the unused `hsm`
  clock are not requested. Key 2 also requests clock 4. Key 1 does not,
  so its logged hash stays `913732d4`.
- `vc5_hdmi_phy_init` for the HDMI1 lane map `{1, 0, CK, 2}`.
- HDMI timing, CSC, VID_CTL, the scheduler, AVI+SPD packet enables when
  the extension block is CEA, and the no-audio MAI reset/error/flush.
- Pixelvalve-4 timing and control, two pixels per clock.
- HVS channel 0 `DISPLIST`, `DISPCTRL`, `DISPBKGND`, and one XRGB8888
  unity display list. Pitch is `h_active * 4` (7680 at 1920).

## Apply order

`vc4_crtc_atomic_enable` on rpi-6.12.y does, in order:
`vc4_hvs_atomic_enable`, `pre_crtc_configure` (runtime resume, clocks,
scrambler, PHY, scheduler, timings), pixelvalve configuration and enable,
`pre_crtc_enable` (CSC, FIFO master), `PV_VCONTROL_VIDEN`, then
`post_crtc_enable` (VID_CTL, `HDMI_ACTIVE`, infoframe enables, recenter).
`vc4_hvs_atomic_flush` ORs `SCALER_DISPBKGND_FILL` after that.

Key 2 issues three groups before that sequence. `vc4_hvs_bind` enables
the core clock, then `vc4_hvs_hw_init` and `vc4_hvs_cob_init`. The
pixelvalve-4 mux is `vc5_hvs_pv_muxing_commit` for `hvs_output` 5.

Two differences from the crtc enable are deliberate:

- Clock 13 is programmed and read back before any HDMI register write.
  Linux enables whatever HSM rate is already running and returns without
  touching the block when that rate is 0.
- The plane words are stored before the pixel valve is enabled. Linux
  copies them in the flush, which returns in the same thread. The
  `HDMI_ACTIVE` poll here can last a second (`wait_for` in Linux is
  1000 ms), so the list has to be in SRAM before the valve runs.
  `FILL` is still last.

`HDMI_ACTIVE` gives up at 1000 ms. The recenter gap is Linux's 1 ms
sleep. `RECENTER_DONE` is polled for 20 ms (Linux polls 1 ms and only
warns). Every poll also has a spin cap. A timeout aborts the apply.

## Key 2 scaler bring-up

These writes are not in the stage-1 plan, so key 1's hash does not
change. Each one is checked against the capture.

- Firmware clock 4 (`RPI_FIRMWARE_CORE_CLK_ID`, DT `<&firmware_clocks 4>`
  on `&hvs`) before any HVS write. The requested minimum is the pixel
  clock clamped to the capture's firmware range, 200..=500 MHz.
  148.5 MHz becomes a 200 MHz floor, which is `fw-clk-core` in
  `clk_summary` (enable count 2, because `vc4_hvs_bind` prepares the
  same clock as both `core_clk` and `disp_clk` on BCM2711). The mailbox
  enables the clock with `SET_CLOCK_STATE` when it is off, reads
  `GET_CLOCK_RATE`, and calls `SET_CLOCK_RATE` only when that rate is
  lower than the floor. A clock that is already faster is left alone,
  the same rule as Linux `clk_set_min_rate` on this id. A read of 0
  aborts at step `core`. The 500 MHz raise `vc4_atomic_commit_tail`
  uses during the modeset is not requested: the capture's steady rate
  is 200 MHz.
- `SCALER_DISPCTRL` read-modify to the capture word `aa0c000e`: scaler
  enable, panic threshold 2 on all three channels, DSP3 mux disabled
  (value 3), and `DISPEIRQ` 0..2. The HVS5 error-IRQ bits
  `vc4_hvs_hw_init` clears are cleared.
- `SCALER_DISPECTRL` bit 31 clear (DSP2 mux 0). The capture's other bits
  (`01bf0000`) are left in place.
- `SCALER_DISPEOLN` bits 31:30 set to 3. That disconnects pixelvalve
  output 4. The capture word is `c0000000`.
- `SCALER_DISPDITHER` bits 31:30 cleared. `bcm2711_pv4_data.hvs_output`
  is 5, so this is the HVS channel-0 to pixelvalve-4 route. The capture
  word is `00000000`. `PV_MUX_CFG` stays `0x20` (RGB order, no swap);
  that register is the valve's pixel mux, not this route.
- `SCALER_DISPBASE2/1/0` from `vc4_hvs_cob_init` for the 44416-pixel
  HVS5 COB: `30000000`, `60103010`, `ad806020`. Channel 0's FIFO is the
  top of that buffer. Without it the channel enable does not leave
  DISABLED.
- Scrambler enable (HDMI1 `HDMI_SCRAMBLER_CTL` bit 0 at `0x1c4`) cleared
  at 340 MHz and below, set above. 1080p60 clears it. The capture's
  other bits (`11f80290`) are not rewritten. The read-modify is after
  clock 13 is on and before the PHY.

The unity list still ends with `SCALER_CTL0_END` (`80000000`). For this
EDID the stored words are control `4800d807`, pointer `c6000000`, pitch
7680, end `80000000`, at word 54 (`dl=00000036`) when the channel was
not already scanning.

## Framebuffer

The scanout is the linker section `.hdmi_fb` at physical `0x0600_0000`,
8 MiB, `NOLOAD`. That address is `__block_end`: the block table at
`0x0400_0000` is 32 MiB. The crash slot at `0x0200_0000` is not used.
The sorted-hash table is the next object, at `0x0680_0000`, and is not
part of the framebuffer. The HVS bus address is the physical address
with `0xC0000000` set (`0xC6000000`). The existing console paints it.
XRGB stores use the painter's swapped form so red is `0x00FF0000`.

## Display-list base

Linux reserves 32 bootloader words and then inserts two 11-word filter
kernels, so a fresh plane node starts at word 54. The capture's
`hvs_dlist_allocs` is kernels at words 32 and 43 and the plane at word
72 (9 words). Words 54..71 are not allocated and are not stale: an
18-word node was freed and the live node was not moved. The apply reads
`SCALER_DISPLIST0` and `SCALER_DISPSTAT0`. A channel in INIT or RUN
whose pointer is at or past word 54 keeps that pointer. Anything else,
including a disabled channel whose pointer is still 72, uses 54. The
unity plane does not sample the filter kernels, so those slots are left
alone. Key 2 then replaces that single-bit enable with the read-modify
in the section above. Key 1 does not write the register.

Right after apply the late slots are `hdmi sc b pending`. Once the
main loop has passed the 500 ms deadline they become the `b` lines.
`clk` is at least 200000000. It is higher when the firmware was already
running the core clock faster, because that rate is not lowered.

On a 1920x1080@60 key-2 apply the stable fields are:

```
hdmi sc a dc=aa0c000e ds=<RUN>/<RUN> dl=00000036
hdmi sc a pv=<PV_STAT> sch=000cb00b phy=00000030 hpd=00000001 clk=200000000
hdmi sc dlist fb=c6000000 pitch=7680 w0=4800d807 end=80000000
hdmi sc b dc=aa0c000e ds=<RUN>/<RUN> dl=00000036
hdmi sc b pv=<PV_STAT> sch=000cb00b phy=00000030 hpd=00000001 clk=200000000
```

`<RUN>` is `SCALER_DISPSTAT0` with bits 31:30 equal to 2. The low 12
bits are the line counter and change between the two reads, and again
in the `b` sample. `<PV_STAT>` is status; the capture's value was
`00000c44` and it is not a fixed programming word.

## Later stages

Stage 3 hardens the sequence (reset ordering, infoframe bytes, error
recovery) and deletes the temporary logging once the mode sticks across
a warm reboot.

## Not mapped from the capture

- Infoframe payload bytes in packet RAM. The plan enables AVI and SPD.
  It does not pack the bytes.
- CEC divider and the audio-prepare registers (`MAI_CONFIG`,
  `AUDIO_PACKET_CONFIG`, `CRP_CFG`, channel map). The no-audio path only
  pulses MAI reset, error, and flush. The scrambler enable bit is
  cleared; the rest of `11f80290` is not rewritten.
- `HDMI_SCHEDULER_CONTROL` bit 5 (`IGNORE_VSYNC_PREDICTS`) is written and
  is clear in the capture. `VID_CTL` bits 29, 23, and 16 are written and
  are clear in the readback. `PV_CONTROL` bit 1 (`FIFO_CLR`) is a pulse.
- Interlace uses the detailed-timing vertical active as Linux's
  `crtc_vdisplay`. There is no interlaced capture to check that against.
- Limited range is used for every mode except 640x480. That matches
  CEA VIC 1 versus the other CEA modes, not a full VIC table.
- Pixel repetition stays 1. The CEA extension's repeat bit is not read.
