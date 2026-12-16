PHDRS { text PT_LOAD FILEHDR PHDRS FLAGS(5); data PT_LOAD FLAGS(6); }
SECTIONS {
  . = 0x200000 + SIZEOF_HEADERS;
  .rodata : { *(.rodata .rodata.*) } :text
  .text : { *(.text .text.*) } :text
  . = ALIGN(4096);
  .data : { *(.data .data.*) } :data
  .bss : { *(.bss .bss.*) } :data
}
