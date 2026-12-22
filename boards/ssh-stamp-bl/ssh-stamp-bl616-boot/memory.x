/*
 * SPDX-FileCopyrightText: 2026 Roman Valls Guimera <brainstorm@nopcode.org>
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 *
 * The bootloader runs in place behind its boot header, from flash offset
 * 0x1000 up to the otadata sectors at 0xE000 (see src/lib.rs).
 */
MEMORY {
    XIP_FLASH (rx) : ORIGIN = 0xA0000000, LENGTH = 0xD000
    OCRAM (rwx) : ORIGIN = 0x62FC0400, LENGTH = 0x4FC00
    WRAM (rwx) : ORIGIN = 0x63010000, LENGTH = 0x28000
}

REGION_ALIAS("REGION_TEXT", XIP_FLASH);
REGION_ALIAS("REGION_RODATA", XIP_FLASH);
REGION_ALIAS("REGION_DATA", OCRAM);
REGION_ALIAS("REGION_BSS", OCRAM);
REGION_ALIAS("REGION_HEAP", OCRAM);
REGION_ALIAS("REGION_STACK", OCRAM);

_hart_stack_size = 16K;

SECTIONS {
    /DISCARD/ : { *(.eh_frame .eh_frame.*) }
} INSERT AFTER .uninit;

/* riscv-rt leaves its start-up sections to the linker, which would put them
   after the last executable section: `.data`, which holds bl-hal's RAM
   routines and is only in RAM once the start-up code has copied it. */
SECTIONS {
    .init.pre_init : { KEEP(*(.init.pre_init)) } > REGION_TEXT
    .init.rust : { KEEP(*(.init.rust)) } > REGION_TEXT
} INSERT AFTER .text;

/* bl-hal's __pre_init zeroes .wram_bss; the bootloader has none, but the
   symbols must exist. */
SECTIONS {
    .wram_bss (NOLOAD) : ALIGN(32) {
        __swram_bss = .;
        *(.wram_bss .wram_bss.*)
        . = ALIGN(32);
        __ewram_bss = .;
    } > WRAM
    __wram_bss_zeroed = 1;
} INSERT AFTER .uninit;
