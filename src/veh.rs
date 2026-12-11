//! Vectored Exception Handler: captura os int3 plantados em `rewrite`,
//! executa a syscall Linux (ou o acesso fs:) e retoma a execução.

use iced_x86::{Code, Instruction, Mnemonic, OpKind, Register};
use std::collections::HashMap;
use std::ptr;
use std::slice;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use windows_sys::Win32::Storage::FileSystem::WriteFile;
use windows_sys::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE};
use windows_sys::Win32::System::Diagnostics::Debug::{
    AddVectoredExceptionHandler, CONTEXT, EXCEPTION_POINTERS,
};
use windows_sys::Win32::System::Threading::{ExitProcess, GetCurrentThreadId};

const EXCEPTION_BREAKPOINT: u32 = 0x8000_0003;
const CONTINUE_SEARCH: i32 = 0;
const CONTINUE_EXECUTION: i32 = -1;

const EBADF: i64 = 9;
const EFAULT: i64 = 14;
const EINVAL: i64 = 22;
const ENOTTY: i64 = 25;
const ENOSYS: i64 = 38;
const EIO: i64 = 5;

const ARCH_SET_FS: u64 = 0x1002;
const ARCH_GET_FS: u64 = 0x1003;

static SITES: OnceLock<HashMap<u64, Instruction>> = OnceLock::new();
/// Base "fs" emulada (no Windows não dá para trocar FS em modo usuário). Um thread só nesta etapa.
pub static FS_BASE: AtomicU64 = AtomicU64::new(0);
pub static TRACE: AtomicBool = AtomicBool::new(false);

pub fn install(sites: HashMap<u64, Instruction>) {
    let _ = SITES.set(sites);
    unsafe { AddVectoredExceptionHandler(1, Some(handler)) };
}

unsafe extern "system" fn handler(info: *mut EXCEPTION_POINTERS) -> i32 {
    unsafe {
        let rec = (*info).ExceptionRecord;
        if (*rec).ExceptionCode as u32 != EXCEPTION_BREAKPOINT {
            return CONTINUE_SEARCH;
        }
        let ctx = &mut *(*info).ContextRecord;
        // No x64 o Windows reporta Rip apontando para o próprio int3 (1º byte da instrução).
        let site = ctx.Rip;
        let Some(ins) = SITES.get().and_then(|m| m.get(&site)).copied() else {
            return CONTINUE_SEARCH;
        };
        if ins.code() == Code::Syscall {
            let ret = syscall(ctx);
            ctx.Rcx = site + 2; // convenção do `syscall`: rcx = rip de retorno
            ctx.R11 = ctx.EFlags as u64;
            ctx.Rax = ret as u64;
            ctx.Rip = site + 2;
        } else {
            if TRACE.load(Ordering::Relaxed) {
                eprintln!("[fs] {site:#x} {:?}", ins.code());
            }
            if let Err(e) = emulate_fs(ctx, &ins) {
                eprintln!("[loader] {e} (em 0x{site:x})");
                std::process::exit(134);
            }
            ctx.Rip = site + ins.len() as u64;
        }
        CONTINUE_EXECUTION
    }
}

fn syscall(c: &CONTEXT) -> i64 {
    let nr = c.Rax;
    let a = [c.Rdi, c.Rsi, c.Rdx, c.R10, c.R8, c.R9];
    if TRACE.load(Ordering::Relaxed) {
        eprintln!("[syscall] nr={nr} args={:x?}", &a[..3]);
    }
    unsafe {
        match nr {
            1 => write(a[0], a[1], a[2]),
            20 => writev(a[0], a[1], a[2]),
            16 => -ENOTTY,                                  // ioctl: não é terminal
            158 => arch_prctl(a[0], a[1]),                 // arch_prctl
            218 => GetCurrentThreadId() as i64,            // set_tid_address
            60 | 231 => ExitProcess(a[0] as u32),          // exit / exit_group
            _ => {
                eprintln!("[loader] syscall {nr} nao implementada, args={:x?}", a);
                -ENOSYS
            }
        }
    }
}

unsafe fn write(fd: u64, buf: u64, count: u64) -> i64 {
    let id = match fd {
        1 => STD_OUTPUT_HANDLE,
        2 => STD_ERROR_HANDLE,
        _ => return -EBADF,
    };
    if count == 0 {
        return 0;
    }
    if buf == 0 {
        return -EFAULT;
    }
    let h = unsafe { GetStdHandle(id) };
    let data = unsafe { slice::from_raw_parts(buf as *const u8, count as usize) };
    let mut off = 0usize;
    while off < data.len() {
        let chunk = (data.len() - off).min(1 << 20) as u32;
        let mut written = 0u32;
        let ok = unsafe {
            WriteFile(h, data[off..].as_ptr(), chunk, &mut written, ptr::null_mut())
        };
        if ok == 0 {
            return if off == 0 { -EIO } else { off as i64 };
        }
        off += written as usize;
    }
    off as i64
}

/// writev(fd, iov, iovcnt): iov = array de { base: u64, len: u64 }.
unsafe fn writev(fd: u64, iov: u64, cnt: u64) -> i64 {
    let mut total = 0i64;
    for i in 0..cnt {
        let base = unsafe { ptr::read_unaligned((iov + i * 16) as *const u64) };
        let len = unsafe { ptr::read_unaligned((iov + i * 16 + 8) as *const u64) };
        let r = unsafe { write(fd, base, len) };
        if r < 0 {
            return if total == 0 { r } else { total };
        }
        total += r;
    }
    total
}

fn arch_prctl(code: u64, addr: u64) -> i64 {
    match code {
        ARCH_SET_FS => {
            FS_BASE.store(addr, Ordering::Relaxed);
            0
        }
        ARCH_GET_FS => {
            if addr == 0 {
                return -EFAULT;
            }
            unsafe { ptr::write_unaligned(addr as *mut u64, FS_BASE.load(Ordering::Relaxed)) };
            0
        }
        _ => -EINVAL,
    }
}

// ---- acesso fs: ----------------------------------------------------------

fn is_imm(k: OpKind) -> bool {
    matches!(
        k,
        OpKind::Immediate8
            | OpKind::Immediate8to16
            | OpKind::Immediate8to32
            | OpKind::Immediate8to64
            | OpKind::Immediate16
            | OpKind::Immediate32
            | OpKind::Immediate32to64
    )
}

fn gpr(c: &mut CONTEXT, r: Register) -> Result<&mut u64, String> {
    Ok(match r {
        Register::RAX => &mut c.Rax,
        Register::RCX => &mut c.Rcx,
        Register::RDX => &mut c.Rdx,
        Register::RBX => &mut c.Rbx,
        Register::RSP => &mut c.Rsp,
        Register::RBP => &mut c.Rbp,
        Register::RSI => &mut c.Rsi,
        Register::RDI => &mut c.Rdi,
        Register::R8 => &mut c.R8,
        Register::R9 => &mut c.R9,
        Register::R10 => &mut c.R10,
        Register::R11 => &mut c.R11,
        Register::R12 => &mut c.R12,
        Register::R13 => &mut c.R13,
        Register::R14 => &mut c.R14,
        Register::R15 => &mut c.R15,
        other => return Err(format!("registrador {other:?} nao suportado no acesso fs:")),
    })
}

fn get_reg(c: &mut CONTEXT, r: Register) -> Result<u64, String> {
    let high = matches!(r, Register::AH | Register::BH | Register::CH | Register::DH);
    let v = *gpr(c, r.full_register())?;
    Ok(if high { v >> 8 } else { v })
}

fn set_reg(c: &mut CONTEXT, r: Register, v: u64) -> Result<(), String> {
    let high = matches!(r, Register::AH | Register::BH | Register::CH | Register::DH);
    let slot = gpr(c, r.full_register())?;
    match r.size() {
        8 => *slot = v,
        4 => *slot = v & 0xffff_ffff, // escrita de 32 bits zera a metade alta
        2 => *slot = (*slot & !0xffff) | (v & 0xffff),
        1 if high => *slot = (*slot & !0xff00) | ((v & 0xff) << 8),
        1 => *slot = (*slot & !0xff) | (v & 0xff),
        n => return Err(format!("tamanho de registrador {n} invalido")),
    }
    Ok(())
}

/// Endereço efetivo com a base fs emulada no lugar do segmento real.
fn ea(c: &mut CONTEXT, ins: &Instruction) -> Result<u64, String> {
    let mut a = FS_BASE.load(Ordering::Relaxed);
    let base = ins.memory_base();
    if base == Register::RIP {
        return Err("acesso fs: relativo a RIP nao suportado".into());
    }
    if base != Register::None {
        a = a.wrapping_add(*gpr(c, base.full_register())?);
    }
    let idx = ins.memory_index();
    if idx != Register::None {
        let iv = *gpr(c, idx.full_register())?;
        a = a.wrapping_add(iv.wrapping_mul(ins.memory_index_scale() as u64));
    }
    Ok(a.wrapping_add(ins.memory_displacement64()))
}

fn read_mem(addr: u64, size: usize) -> u64 {
    unsafe {
        match size {
            1 => *(addr as *const u8) as u64,
            2 => ptr::read_unaligned(addr as *const u16) as u64,
            4 => ptr::read_unaligned(addr as *const u32) as u64,
            _ => ptr::read_unaligned(addr as *const u64),
        }
    }
}

fn write_mem(addr: u64, size: usize, v: u64) {
    unsafe {
        match size {
            1 => *(addr as *mut u8) = v as u8,
            2 => ptr::write_unaligned(addr as *mut u16, v as u16),
            4 => ptr::write_unaligned(addr as *mut u32, v as u32),
            _ => ptr::write_unaligned(addr as *mut u64, v),
        }
    }
}

/// Emula `mov` com operando fs: (leitura, escrita ou imediato). Outras instruções: erro explícito.
fn emulate_fs(c: &mut CONTEXT, ins: &Instruction) -> Result<(), String> {
    if ins.mnemonic() != Mnemonic::Mov || ins.op_count() != 2 {
        return Err(format!("instrucao com prefixo fs: ainda nao emulada: {:?}", ins.code()));
    }
    let size = ins.memory_size().size();
    match (ins.op0_kind(), ins.op1_kind()) {
        (OpKind::Register, OpKind::Memory) => {
            let v = read_mem(ea(c, ins)?, size);
            set_reg(c, ins.op0_register(), v)
        }
        (OpKind::Memory, OpKind::Register) => {
            let v = get_reg(c, ins.op1_register())?;
            write_mem(ea(c, ins)?, size, v);
            Ok(())
        }
        (OpKind::Memory, k) if is_imm(k) => {
            write_mem(ea(c, ins)?, size, ins.immediate(1));
            Ok(())
        }
        _ => Err(format!("forma de instrucao fs: nao suportada: {:?}", ins.code())),
    }
}
