ENTRY(_start)

BOOT_PI4_FLAG = 0;
/* Linux text_offset, not the absolute load address. QEMU virt RAM starts at
   0x40000000, so an offset of 0x80000 lands at physical 0x40080000. The
   ARM64 magic is zero on this image, so QEMU loads the raw file at its
   machine default and does not apply this field. */
KERNEL_PHYS = 0x80000;
BOOT_ARM64_MAGIC = 0;

SECTIONS
{
    /* QEMU loads the raw image at physical 0x40080000 (RAM 0x40000000 + 0x80000).
       The link address is that physical address with the upper bits set, so
       the kernel runs from TTBR1. Bits 47:0 still equal the physical address.
       objcopy -O binary starts at the lowest LMA, so the file stays the size
       of the image. The Pi 4 image uses board/pi4/link.ld. */
    . = 0xFFFF000040080000;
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

    /* Virtio rings and buffers. Mapped Normal non-cacheable once the MMU is on. */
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

    /* Heap sits in RAM, after the image. Stack grows down from 0x40080000.
       The MMU leaves one guard page unmapped under the 256 KiB stack. */
    . = ALIGN(4096);
    __heap_start = .;
    . += 0x200000; /* 2MB heap */
    __heap_end = .;

    /* 32 MiB into guest RAM. QEMU reloads the image on reset and does not
       clear the rest, and boot does not zero this section. */
    .crash 0xFFFF000042000000 (NOLOAD) :
    {
        __crash_start = .;
        . += 8192;
        __crash_end = .;
    }

    /* Domain table for the 512 MiB guest. Above the crash slot.
       Not loaded, not zeroed. */
    .block 0xFFFF000043000000 (NOLOAD) :
    {
        __block_start = .;
        . += 0x1000000; /* 16 MiB */
        __block_end = .;
    }
    ASSERT(__block_start > __heap_end, "block region overlaps the heap")
    ASSERT(__block_start > __crash_end, "block region overlaps crash")

    /* Two sorted-hash copies, same size as the Pi reservation. The 512 MiB
       guest ends at 0x60000000. Not loaded, not zeroed. */
    .hashes 0xFFFF000044000000 (NOLOAD) :
    {
        __hash_start = .;
        . += 0x10400000;
        __hash_end = .;
    }
    ASSERT(__hash_start == __block_end, "hash table is not the next object")
    ASSERT(__hash_start > __heap_end, "hash table overlaps the heap")
    ASSERT(__hash_start > __crash_end, "hash table overlaps crash")
    ASSERT(__hash_end - __hash_start == 0x10400000, "hash region size")
    ASSERT(__hash_end <= 0xFFFF000060000000, "hash table runs past guest RAM")
}
