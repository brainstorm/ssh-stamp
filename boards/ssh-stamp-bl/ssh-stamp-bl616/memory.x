/*
 * SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 *
 * BL616 layout for riscv-rt's link.x, running in place from flash.
 *
 * The firmware lives in an A/B slot and the bootloader maps whichever slot
 * it starts at 0xA000_0000 (see ssh-stamp-bl616-boot), so the same image
 * runs from either. XIP_FLASH is one slot long, which makes the linker
 * reject an image that would not fit. Data, BSS, heap and stack live in
 * OCRAM; the Wi-Fi DMA buffers and `wram_bss!` statics live in WRAM, as
 * bl-hal's own RAM layout places them.
 */
MEMORY {
    XIP_FLASH (rx) : ORIGIN = 0xA0000000, LENGTH = 0x1F0000
    OCRAM (rwx) : ORIGIN = 0x62FC0400, LENGTH = 0x4FC00
    WRAM (rwx) : ORIGIN = 0x63010000, LENGTH = 0x28000
}

REGION_ALIAS("REGION_TEXT", XIP_FLASH);
REGION_ALIAS("REGION_RODATA", XIP_FLASH);
REGION_ALIAS("REGION_DATA", OCRAM);
REGION_ALIAS("REGION_BSS", OCRAM);
REGION_ALIAS("REGION_HEAP", OCRAM);
REGION_ALIAS("REGION_STACK", OCRAM);

/* riscv-rt takes the rest of OCRAM for the stack; fail the link below this. */
_hart_stack_size = 32K;

SECTIONS {
    /DISCARD/ : { *(.eh_frame .eh_frame.*) }
} INSERT AFTER .uninit;

SECTIONS {
    .wram_bss (NOLOAD) : ALIGN(32) {
        __swram_bss = .;
        *(.wram_bss .wram_bss.*)
        . = ALIGN(32);
        __ewram_bss = .;
    } > WRAM
    __wram_bss_zeroed = 1; /* marker required by bl_hal::wram::WramCell */
    .wifi_ram (NOLOAD) : ALIGN(32) {
        *(.wifi_ram .wifi_ram.*)
    } > WRAM
} INSERT AFTER .uninit;

/* bl-hal's __pre_init zeroes .wram_bss; 96 KiB is what the CPU keeps under every EM_SEL setting. */
ASSERT(__ewram_bss <= ORIGIN(WRAM) + 96K, ".wram_bss exceeds the 96 KiB boot-time WRAM partition");
