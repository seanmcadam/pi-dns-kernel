# Native HDMI bring-up

`display.hdmi_warm_native` is a Pi 4 warm-handover key. It is omitted
when it is 0. Values outside 0..=2 are rejected.

- 0 is the 0.2.25 path. Nothing in this document runs.
- 1 waits until hot-plug is stable, reads the EDID, and logs the modeset
  plan Linux vc4 would use. It does not program clocks, the PHY, the
  pixel valve, or the HVS, and it does not allocate a framebuffer.
- 2 does the same log, then applies the plan so HDMI1 scans our
  framebuffer. A failure logs the step and leaves the 0.2.25 path to
  run. Cold boot, Pi 5, and virt are unchanged.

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
```

Key 1 logs the first two lines. Key 2 logs all four when the apply gets
far enough to turn the HSM clock on. A failure before that clock omits
the verify line: `vc4_hdmi_runtime_resume` will not touch the HDMI block
while that clock reads as zero, because the read can stall the CPU.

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

`step` on failure is `edid`, `miss`, `fit`, `fb`, `plan`, `dlist`,
`hvs`, `clock`, `resume`, `phy`, `timing`, `pv`, `pven`, `csc`,
`viden`, `vid`, `mode`, `active`, `pkt`, `fifo`, or `fill`.

## The plan

The target is HDMI1, pixelvalve-4, and HVS channel 0 (the first channel
`vc4_atomic_check` gives pixelvalve-4 when it is the only output). The
ordered writes follow rpi-6.12.y `vc4_hdmi.c`, `vc4_hdmi_phy.c`,
`vc4_crtc.c`, `vc4_hvs.c`, and `vc4_plane.c`:

- Mailbox clock 13 (`RPI_FIRMWARE_M2MC_CLK_ID`, the DT "hdmi" clock) at
  `max(120 MHz, tmds/100*101)`. Clock 14 (`RPI_FIRMWARE_PIXEL_BVB_CLK_ID`)
  at 75 MHz for 148.5 MHz and below. `fw-clk-pixel` and the unused `hsm`
  clock are not requested.
- `vc5_hdmi_phy_init` for the HDMI1 lane map `{1, 0, CK, 2}`.
- HDMI timing, CSC, VID_CTL, the scheduler, AVI+SPD packet enables when
  the extension block is CEA, and the no-audio MAI reset/error/flush.
- Pixelvalve-4 timing and control, two pixels per clock.
- HVS channel 0 `DISPLIST`, `DISPCTRL`, `DISPBKGND`, and one XRGB8888
  unity display list. Pitch is `h_active * 4` (7680 at 1920).

## Apply order

`vc4_crtc_atomic_enable` on rpi-6.12.y does, in order:
`vc4_hvs_atomic_enable`, `pre_crtc_configure` (runtime resume, clocks,
PHY, scheduler, timings), pixelvalve configuration and enable,
`pre_crtc_enable` (CSC, FIFO master), `PV_VCONTROL_VIDEN`, then
`post_crtc_enable` (VID_CTL, `HDMI_ACTIVE`, infoframe enables, recenter).
`vc4_hvs_atomic_flush` ORs `SCALER_DISPBKGND_FILL` after that.

Two differences are deliberate:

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

## Framebuffer

The scanout is the linker section `.hdmi_fb` at physical `0x0600_0000`,
8 MiB, `NOLOAD`. That address is `__block_end`: the block table at
`0x0400_0000` is 32 MiB and is the last fixed reservation below the GPU
split. The crash slot at `0x0200_0000` is not used. The HVS bus address
is the physical address with `0xC0000000` set (`0xC6000000`). The
existing console paints it. XRGB stores use the painter's swapped form
so red is `0x00FF0000`.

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
alone. `SCALER_DISPCTRL` bit 31 is set if it is clear. The other bits of
that register are not rewritten.

## Later stages

Stage 3 hardens the sequence (reset ordering, infoframe bytes, error
recovery) and deletes the temporary logging once the mode sticks across
a warm reboot.

## Not mapped from the capture

- Infoframe payload bytes in packet RAM. The plan enables AVI and SPD.
  It does not pack the bytes.
- CEC divider, the scrambler (`0x11f80290` in the capture; 1080p60 does
  not enable scrambling), and the audio-prepare registers
  (`MAI_CONFIG`, `AUDIO_PACKET_CONFIG`, `CRP_CFG`, channel map). The
  no-audio path only pulses MAI reset, error, and flush.
- HVS core clock (firmware id 4). The driver sets a minimum; the capture
  shows 200 MHz, which is not that floor. If the firmware left that
  clock off, the channel enable does not scan.
- `HDMI_SCHEDULER_CONTROL` bit 5 (`IGNORE_VSYNC_PREDICTS`) is written and
  is clear in the capture. `VID_CTL` bits 29, 23, and 16 are written and
  are clear in the readback. `PV_CONTROL` bit 1 (`FIFO_CLR`) is a pulse.
- Interlace uses the detailed-timing vertical active as Linux's
  `crtc_vdisplay`. There is no interlaced capture to check that against.
- Limited range is used for every mode except 640x480. That matches
  CEA VIC 1 versus the other CEA modes, not a full VIC table.
- Pixel repetition stays 1. The CEA extension's repeat bit is not read.
