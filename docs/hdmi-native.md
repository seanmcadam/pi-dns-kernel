# Native HDMI bring-up

Stage 1 does not write the display hardware. After a Pi 4 warm handover,
`display.hdmi_warm_native` = 1 waits until hot-plug is stable, reads the
EDID, and logs the modeset plan Linux vc4 would use. The key is omitted
when it is 0. Key 0 is the 0.2.25 path.

The legacy warm path normally stops on the first high. With the key set
it waits for the same three highs as the re-bring-up and firmware paths,
then continues with that legacy bring-up. It does not program clocks,
the PHY, the pixel valve, or the HVS, and it does not allocate a
framebuffer of its own.

## What is logged

Both lines are at most 80 bytes:

```
hdmi native edid ok=<0|1> csum=<ok|bad|miss|none> <w>x<h>@<hz> pclk=<khz>
hdmi native plan n=<writes> hash=<crc32>
```

`csum=bad` means a present block failed its checksum. The preferred
detailed timing is still used when the header matches and the blanking
covers the sync. `miss` means the mailbox read failed. `none` means no
port had hot-plug. The hash is the CRC-32 of the plan for framebuffer
address 0. For the captured 1920x1080@60 EDID the lines are:

```
hdmi native edid ok=1 csum=ok 1920x1080@60 pclk=148500
hdmi native plan n=89 hash=913732d4
```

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
  unity display list.

## Later stages

Stage 2 applies this plan on the hardware behind the same key. Stage 3
hardens the sequence (reset ordering, infoframe bytes, error recovery)
and deletes the temporary logging once the mode sticks across a warm
reboot.

## Not mapped from the capture

- Display-list base. Linux reserves 32 bootloader words plus two
  11-word filter kernels, which is word 54. The capture's list starts
  at word 72. The extra 18 words are not accounted for, so the plan
  uses 54.
- `SCALER_DISPCTRL` (the global register, capture `0xaa0c000e`). It is a
  read-modify of IRQ, panic, and mux bits. The per-channel
  `SCALER_DISPCTRL0` is fully determined.
- Infoframe payload bytes in packet RAM. The plan enables AVI and SPD.
  It does not pack the bytes.
- CEC divider, the scrambler (`0x11f80290` in the capture; 1080p60 does
  not enable scrambling), and the audio-prepare registers
  (`MAI_CONFIG`, `AUDIO_PACKET_CONFIG`, `CRP_CFG`, channel map). The
  no-audio path only pulses MAI reset, error, and flush.
- `PV_MUX_CFG` is written (`0x20`) but is not in the `crtc4_regs` dump.
- HVS core clock (firmware id 4). The driver sets a minimum; the capture
  shows 200 MHz, which is not that floor.
- `HDMI_SCHEDULER_CONTROL` bit 5 (`IGNORE_VSYNC_PREDICTS`) is written and
  is clear in the capture. `VID_CTL` bits 29, 23, and 16 are written and
  are clear in the readback. `PV_CONTROL` bit 1 (`FIFO_CLR`) is a pulse.
- Interlace uses the detailed-timing vertical active as Linux's
  `crtc_vdisplay`. There is no interlaced capture to check that against.
- Limited range is used for every mode except 640x480. That matches
  CEA VIC 1 versus the other CEA modes, not a full VIC table.
- Pixel repetition stays 1. The CEA extension's repeat bit is not read.
