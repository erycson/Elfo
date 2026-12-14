//! A Linux system call keeps every register but rax, rcx and r11. The syscall trampolines call Rust,
//! and Win64 code may change xmm0-5 and the upper parts of the vector registers, and the child of
//! `RtlCloneUserProcess` starts without the others. So the SIMD state goes to the stack around the
//! call; the stack is part of what a fork copies.

use crate::sys;
use std::sync::atomic::{AtomicU8, Ordering};

/// 1 when the processor reports which parts of its state are in use (`xgetbv` with ecx = 1), which
/// tells whether the guest has anything in the upper parts.
static IN_USE: AtomicU8 = AtomicU8::new(0);

/// The function the syscall trampolines call, with the signature of [`sys::fast`].
pub fn entry() -> usize {
    let avx = std::arch::is_x86_feature_detected!("avx");
    let in_use = std::arch::x86_64::__cpuid_count(0xD, 1).eax & 4 != 0;
    IN_USE.store(u8::from(avx && in_use), Ordering::Relaxed);
    saving as *const () as usize
}

/// Frame, aligned to 64 bytes: shadow space (32), arguments 5 to 7 (24), mxcsr (4), the mask of the
/// upper parts saved (4), xmm0-15 (256), padding (64) and the `xsave` area (2688: the legacy part,
/// the header, ymm, the AVX-512 masks, the upper halves of zmm0-15 and zmm16-31).
#[unsafe(naked)]
extern "win64" fn saving() {
    std::arch::naked_asm!(
        "push rbx",
        "mov rbx, rsp",
        "sub rsp, 3072",
        "and rsp, -64",
        ".irp n,0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15",
        "movaps [rsp + 64 + \\n * 16], xmm\\n",
        ".endr",
        "stmxcsr [rsp + 56]",
        "mov dword ptr [rsp + 60], 0",
        "cmp byte ptr [rip + {in_use}], 0",
        "je 2f",
        "mov r10, rcx",
        "mov r11, rdx",
        "mov ecx, 1",
        "xgetbv",
        // AVX (bit 2) and AVX-512 (bits 5 to 7). Clean upper parts are left alone: writing them,
        // even with zeros, slows the SSE code that follows.
        "and eax, 0xe4",
        "jz 1f",
        "mov [rsp + 60], eax",
        // `xsave` does not clear the rest of its header, and `xrstor` faults if it is not zero.
        "xor edx, edx",
        ".irp n,0,1,2,3,4,5,6,7",
        "mov qword ptr [rsp + 896 + \\n * 8], rdx",
        ".endr",
        "xsave64 [rsp + 384]",
        "vzeroupper",
        "1:",
        "mov rcx, r10",
        "mov rdx, r11",
        "2:",
        // The caller's arguments 5 to 7 are past rbx, the return address and the shadow space.
        "mov rax, [rbx + 48]",
        "mov [rsp + 32], rax",
        "mov rax, [rbx + 56]",
        "mov [rsp + 40], rax",
        "mov rax, [rbx + 64]",
        "mov [rsp + 48], rax",
        "call {fast}",
        "mov r10, rax",
        "mov eax, [rsp + 60]",
        "test eax, eax",
        "jz 3f",
        "xor edx, edx",
        "xrstor64 [rsp + 384]",
        "3:",
        // After `xrstor`, which writes the low halves too.
        ".irp n,0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15",
        "movaps xmm\\n, [rsp + 64 + \\n * 16]",
        ".endr",
        "ldmxcsr [rsp + 56]",
        "mov rax, r10",
        "mov rsp, rbx",
        "pop rbx",
        "ret",
        in_use = sym IN_USE,
        fast = sym sys::fast,
    )
}
