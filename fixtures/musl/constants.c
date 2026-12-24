// Constants kept among the code, as OpenSSL keeps its table of P-256 points: the loader must not
// patch the bytes of them that read as a `syscall` or an `fs:` access.
#include <stdio.h>
#include <string.h>

// Each row has bytes no instruction starts with (06) on both sides of `mov eax, 1; syscall` and
// of `mov rax, fs:[0]`.
#define ROW                                                                          \
    ".byte 0x06,0x06,0x06,0x06, 0xb8,0x01,0,0,0, 0x0f,0x05, 0x06,0x06,0x06,0x06\n"  \
    ".byte 0x64,0x48,0x8b,0x04,0x25,0,0,0,0, 0x06,0x06,0x06,0x06\n"

__asm__(".text\n"
        ".balign 64\n"
        "table:\n" ROW ROW ROW ROW
        "table_end:\n"
        ".section .rodata\n"
        "copy:\n" ROW ROW ROW ROW
        ".text\n");

extern const unsigned char table[], table_end[], copy[];

int main(void) {
    size_t len = table_end - table, changed = 0;
    for (size_t i = 0; i < len; i++)
        changed += ((volatile const unsigned char *)table)[i] != copy[i];
    printf("%zu of %zu constants changed\n", changed, len);
    return changed != 0;
}
