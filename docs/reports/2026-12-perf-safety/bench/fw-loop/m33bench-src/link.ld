ENTRY(bench_init)
EXTERN(bench_init bench_tick bench_sub bench_snapshot)
MEMORY { ROM (rx) : ORIGIN = 0x10000000, LENGTH = 512K  RAM (rwx) : ORIGIN = 0x20000000, LENGTH = 256K }
SECTIONS {
  .text : { *(.text .text.*) *(.rodata .rodata.*) } > ROM
  .data : { *(.data .data.*) } > RAM
  .bss : { *(.bss .bss.*) *(COMMON) } > RAM
  /DISCARD/ : { *(.ARM.exidx*) *(.ARM.attributes) *(.comment) }
}
