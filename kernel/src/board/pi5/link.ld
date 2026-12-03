ENTRY(_start)

BOOT_PI4_FLAG = 0;
KERNEL_PHYS = 0x200000;
/* Zero so the Pi 5 firmware keeps treating kernel_2712.img as a raw
   binary and honors kernel_address=0x200000. */
BOOT_ARM64_MAGIC = 0;

SECTIONS
{
    /* The Pi 5 firmware loads kernel_2712.img at physical 0x200000.
       kernel_address=0x200000 in config.txt asks for that address explicitly.
       The link address is that physical address in the upper half (TTBR1).
       boot.s drops EL2 to EL1 before the MMU is on. This image has not
       been tested on hardware. */
    . = 0xFFFF000000200000;
    __stack_top = .;

    .text :
    {
        __text_start = .;
        KEEP(*(.text.boot))
        . = ALIGN(2048);
        KEEP(*(.text.vectors))
        *(.text*)
        . = ALIGN(4096);
        __text_end = .;
    }

    .rodata :
    {
        __rodata_start = .;
        *(.rodata*)
        . = ALIGN(4096);
        __rodata_end = .;
    }

    .data :
    {
        __data_start = .;
        *(.data*)
        . = ALIGN(4096);
    }

    .eh_frame_hdr : { *(.eh_frame_hdr) *(.eh_frame_hdr.*) }
    .eh_frame : { *(.eh_frame) *(.eh_frame.*) }

    .bootid :
    {
        KEEP(*(.bootid))
        KEEP(*(.bootid.*))
        . = ALIGN(8);
        __data_end = .;
    }

    .bss ALIGN(4096) (NOLOAD) :
    {
        __bss_start = .;
        *(.bss*)
        *(COMMON)
        . = ALIGN(4096);
        __bss_end = .;
    }

    /* Virtio rings are not linked into the Pi 5 image. The symbols stay so
       the MMU code can describe an empty DMA window. */
    .dma ALIGN(4096) (NOLOAD) :
    {
        __dma_start = .;
        . = ALIGN(64);
        *(.dma.mbox)
        . = ALIGN(64);
        *(.dma)
        *(.dma.*)
        . = ALIGN(4096);
        __dma_end = .;
    }

    /* Heap sits after the image. The stack grows down from 0x200000.
       The MMU leaves one guard page unmapped under the 256 KiB stack.
       0x200000 - 256 KiB is still above the ATF reservation at 0..0x80000. */
    . = ALIGN(4096);
    __heap_start = .;
    . += 0x200000; /* 2MB heap */
    __heap_end = .;

    /* 32 MiB. Same role as the Pi 4 slot: not loaded, not zeroed. */
    .crash 0xFFFF000002000000 (NOLOAD) :
    {
        __crash_start = .;
        . += 8192;
        __crash_end = .;
    }

    /* Domain table. Above the crash slot. Not loaded, not zeroed. */
    .block 0xFFFF000004000000 (NOLOAD) :
    {
        __block_start = .;
        . += 0x2000000; /* 32 MiB */
        __block_end = .;
    }
    ASSERT(__block_start > __heap_end, "block region overlaps the heap")
    ASSERT(__block_start > __crash_end, "block region overlaps crash")

    /* Two sorted-hash copies, same size as the Pi 4 reservation. There is
       no scanout section on this image, so the table starts at __block_end.
       ATF owns 0..0x80000. A Pi 5 firmware reserve of 8 MiB sits at the top
       of the first 1 GiB (0x3F800000). Not loaded, not zeroed. */
    .hashes 0xFFFF000006000000 (NOLOAD) :
    {
        __hash_start = .;
        . += 0x10400000;
        __hash_end = .;
    }
    ASSERT(__hash_start == __block_end, "hash table is not the next object")
    ASSERT(__hash_start > __heap_end, "hash table overlaps the heap")
    ASSERT(__hash_start > __crash_end, "hash table overlaps crash")
    ASSERT(__hash_end - __hash_start == 0x10400000, "hash region size")
    ASSERT(__hash_end <= 0xFFFF00003F800000, "hash table overlaps the firmware reserve")
}
