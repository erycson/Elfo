//! Desmontagem linear (iced-x86) e reescrita das seções executáveis.
//!
//! Três formas de tratar uma instrução:
//! - `syscall` (0F 05) vira int3 + nop (2 bytes). O VEH executa a syscall (caminho lento).
//! - Trampolim de syscall: uma janela de instruções lineares (>= 5 bytes) terminando no
//!   `syscall` vira `jmp rel32` para um stub. O stub executa a cópia da janela (que deixa o
//!   número em rax), chama `sys::fast` e volta. Vale para qualquer número de syscall.
//! - Trampolim de fs: um acesso absoluto `fs:[disp]` vira `jmp` para um stub. O stub guarda um
//!   registrador livre, lê a base de fs do TEB (`gs:[0x28]`, por thread), refaz o acesso com
//!   essa base no lugar do segmento e restaura o registrador. Não toca nas flags.
//!   Outras formas de acesso fs: continuam em int3 (VEH emula).
//!
//! Uma janela só é usada se nenhuma instrução dela desvia nem usa RIP relativo, e se nenhum
//! alvo de salto cai dentro dela depois do início. Senão, int3.
//!
//! Só bytes em fronteira de instrução são alterados, então 0F 05 dentro de
//! imediato ou deslocamento não é confundido com syscall.
//!
//! Limitação: salto indireto (jmp/call por registrador ou memória) não tem alvo conhecido,
//! então não é verificado. O código do musl não gera esse padrão no meio de uma janela.

use crate::elf::{Elf, PF_X};
use crate::fsemu::TEB_FS_OFF;
use crate::sinais::entrega;
use crate::{image, mem, mm, processo, sys, trace};
use iced_x86::{
    Code, Decoder, DecoderOptions, Encoder, FlowControl, Instruction, OpKind, Register,
};
use std::collections::BTreeSet;
use std::{env, ptr, slice};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_READWRITE, VirtualAlloc, VirtualProtect,
};

const INT3: u8 = 0xCC;
const NOP: u8 = 0x90;
const GRAN: u64 = 0x10000;
/// Tamanho reservado por stub (o corpo mais o jmp de volta cabe com folga).
const STUB_MAX: usize = 192;
/// Variável de ambiente que desliga os trampolins (para comparar com o caminho do VEH).
const VAR_SEM_TRAMP: &str = "ELFO_NO_TRAMP";
/// Bytes mínimos para acomodar `jmp rel32`.
const JMP_LEN: u64 = 5;
/// Registradores que o trampolim de fs pode usar como base temporária (nunca rsp/rbp).
const SCRATCH: [Register; 10] = [
    Register::R11,
    Register::R10,
    Register::R9,
    Register::R8,
    Register::RDI,
    Register::RSI,
    Register::RDX,
    Register::RCX,
    Register::RBX,
    Register::RAX,
];

/// Uma instrução que vira `jmp` para um stub. A janela `ip..ret` é substituída.
#[derive(Clone)]
struct Tramp {
    /// Início da janela (onde entra o jmp).
    ip: u64,
    /// Fim da janela: instrução seguinte à original, para onde o stub volta.
    ret: u64,
    /// Corpo do stub, sem o jmp final.
    corpo: Vec<u8>,
    /// A instrução original, para cair no int3 se o trampolim não puder ser instalado.
    sys: Instruction,
}

/// Resultado da varredura: o que vira int3 e o que vira trampolim.
#[derive(Default)]
struct Scan {
    traps: Vec<Instruction>,
    tramps: Vec<Tramp>,
}

/// Instruções de `code` (carregado em `ip0`) que precisam de int3.
#[cfg(test)]
pub fn sites_in(code: &[u8], ip0: u64) -> Vec<Instruction> {
    scan(code, ip0).traps
}

fn scan(code: &[u8], ip0: u64) -> Scan {
    let mut todas: Vec<Instruction> = Vec::new();
    let mut dec = Decoder::with_ip(64, code, ip0, DecoderOptions::NONE);
    let mut ins = Instruction::default();
    while dec.can_decode() {
        dec.decode_out(&mut ins);
        todas.push(ins);
    }
    // Alvos de salto direto: nenhuma janela pode conter um deles depois do início.
    let alvos: BTreeSet<u64> = todas
        .iter()
        .filter(|i| !i.is_invalid() && desvio_direto(i))
        .map(Instruction::near_branch_target)
        .collect();

    let mut out = Scan::default();
    for k in 0..todas.len() {
        let ins = todas[k];
        if ins.is_invalid() {
            continue;
        }
        if ins.code() == Code::Syscall {
            match janela(&todas, k, &alvos, code, ip0) {
                Some(t) => out.tramps.push(t),
                None => out.traps.push(ins),
            }
        } else if ins.segment_prefix() == Register::FS {
            match fs_tramp(&ins, &alvos) {
                Some(t) => out.tramps.push(t),
                None => out.traps.push(ins),
            }
        }
    }
    out
}

/// Desvio direto (call, jmp ou jcc com alvo fixo no código).
fn desvio_direto(i: &Instruction) -> bool {
    matches!(
        i.flow_control(),
        FlowControl::Call | FlowControl::UnconditionalBranch | FlowControl::ConditionalBranch
    ) && matches!(
        i.op0_kind(),
        OpKind::NearBranch16 | OpKind::NearBranch32 | OpKind::NearBranch64
    )
}

/// Instrução que pode ser copiada para o stub sem mudar de significado.
fn copiavel(i: &Instruction) -> bool {
    !i.is_invalid()
        && i.code() != Code::Syscall
        && i.segment_prefix() != Register::FS
        && i.flow_control() == FlowControl::Next
        && !i.is_ip_rel_memory_operand()
}

/// Janela de pelo menos 5 bytes que termina no syscall `todas[k]`, ou None se não der.
fn janela(
    todas: &[Instruction],
    k: usize,
    alvos: &BTreeSet<u64>,
    code: &[u8],
    ip0: u64,
) -> Option<Tramp> {
    let sys = todas[k];
    let ret = sys.ip() + sys.len() as u64;
    let mut j = k;
    while ret - todas[j].ip() < JMP_LEN {
        if j == 0 {
            return None;
        }
        j -= 1;
        if !copiavel(&todas[j]) {
            return None;
        }
    }
    let ini = todas[j].ip();
    // Um alvo de salto dentro de (ini, syscall] faria o stub ser pulado no meio.
    if alvos.range(ini + 1..=sys.ip()).next().is_some() {
        return None;
    }
    let a = (ini - ip0) as usize;
    let b = (sys.ip() - ip0) as usize;
    Some(Tramp {
        ip: ini,
        ret,
        corpo: corpo_sys(&code[a..b]),
        sys,
    })
}

/// Trampolim para `fs:[disp]` absoluto (sem base nem índice). Refaz a instrução com um
/// registrador livre como base, com a base de fs carregada do TEB logo antes.
fn fs_tramp(ins: &Instruction, alvos: &BTreeSet<u64>) -> Option<Tramp> {
    let ini = ins.ip();
    let ret = ini + ins.len() as u64;
    if ins.segment_prefix() != Register::FS
        || ins.memory_base() != Register::None
        || ins.memory_index() != Register::None
        || ins.is_ip_rel_memory_operand()
        || (ins.len() as u64) < JMP_LEN
    {
        return None;
    }
    if alvos.range(ini + 1..ret).next().is_some() {
        return None;
    }
    let usados: Vec<Register> = (0..ins.op_count())
        .filter(|&i| ins.op_kind(i) == OpKind::Register)
        .map(|i| ins.op_register(i).full_register())
        .collect();
    let s = *SCRATCH
        .iter()
        .find(|r| !usados.contains(&r.full_register()))?;

    let mut acesso = *ins;
    acesso.set_segment_prefix(Register::None);
    acesso.set_memory_base(s);
    let mut enc = Encoder::new(64);
    enc.encode(&acesso, 0).ok()?;
    let refeito = enc.take_buffer();

    let mut corpo = Vec::with_capacity(48);
    corpo.extend_from_slice(&LEA_RED_ZONE_BAIXO);
    corpo.extend(push_pop(s, false));
    corpo.extend(carrega_base_fs(s));
    corpo.extend(refeito);
    corpo.extend(push_pop(s, true));
    corpo.extend_from_slice(&LEA_RED_ZONE_CIMA);
    Some(Tramp {
        ip: ini,
        ret,
        corpo,
        sys: *ins,
    })
}

/// `lea rsp, [rsp-128]` e `lea rsp, [rsp+128]`: pulam a zona vermelha do convidado.
const LEA_RED_ZONE_BAIXO: [u8; 5] = [0x48, 0x8D, 0x64, 0x24, 0x80];
const LEA_RED_ZONE_CIMA: [u8; 8] = [0x48, 0x8D, 0xA4, 0x24, 0x80, 0x00, 0x00, 0x00];

/// `push r` (ou `pop r`) para um registrador de 64 bits.
fn push_pop(r: Register, pop: bool) -> Vec<u8> {
    let n = r.number() as u8;
    let mut v = Vec::with_capacity(2);
    if n >= 8 {
        v.push(0x41);
    }
    v.push(if pop { 0x58 } else { 0x50 } + (n & 7));
    v
}

/// `mov r, gs:[TEB_FS_OFF]`: lê a base de fs do Linux do TEB do thread atual.
fn carrega_base_fs(r: Register) -> Vec<u8> {
    let n = r.number() as u8;
    let rex = 0x48 | if n >= 8 { 0x04 } else { 0 };
    let mut v = vec![0x65, rex, 0x8B, ((n & 7) << 3) | 0x04, 0x25];
    v.extend_from_slice(&TEB_FS_OFF.to_le_bytes());
    v
}

/// Corpo do stub de syscall: a cópia da janela, depois a chamada a `sys::fast` no ABI Win64.
/// Onde, depois das instruções realocadas, fica o int3 do clone de thread.
const INT3_DO_CLONE: usize = 25;

fn corpo_sys(reloc: &[u8]) -> Vec<u8> {
    let fast = sys::fast as *const () as usize as u64;
    let mut c: Vec<u8> = Vec::with_capacity(STUB_MAX);
    // 1) instruções originais da janela (rax recebe o número do syscall aqui)
    c.extend_from_slice(reloc);
    // 2) zona vermelha do convidado
    c.extend_from_slice(&LEA_RED_ZONE_BAIXO);
    // push rbx, rcx, r11, rdi, rsi, rdx, r8, r9, r10
    c.extend_from_slice(&[
        0x53, 0x51, 0x41, 0x53, 0x57, 0x56, 0x52, 0x41, 0x50, 0x41, 0x51, 0x41, 0x52,
    ]);
    // mov rbx, rsp ; and rsp, -16 ; sub rsp, 64
    c.extend_from_slice(&[
        0x48, 0x89, 0xE3, 0x48, 0x83, 0xE4, 0xF0, 0x48, 0x83, 0xEC, 0x40,
    ]);
    // args 5..7 na pilha (Win64): [rsp+32]=r10, [rsp+40]=r8, [rsp+48]=r9
    c.extend_from_slice(&[0x4C, 0x89, 0x54, 0x24, 0x20]);
    c.extend_from_slice(&[0x4C, 0x89, 0x44, 0x24, 0x28]);
    c.extend_from_slice(&[0x4C, 0x89, 0x4C, 0x24, 0x30]);
    // rcx=nr (rax), rdx=rdi, r8=rsi, r9=rdx (nesta ordem, para não perder valores)
    c.extend_from_slice(&[0x49, 0x89, 0xD1]); // mov r9, rdx
    c.extend_from_slice(&[0x49, 0x89, 0xF0]); // mov r8, rsi
    c.extend_from_slice(&[0x48, 0x89, 0xFA]); // mov rdx, rdi
    c.extend_from_slice(&[0x48, 0x89, 0xC1]); // mov rcx, rax
    c.extend_from_slice(&[0x48, 0xB8]); // mov rax, fast
    c.extend_from_slice(&fast.to_le_bytes());
    c.extend_from_slice(&[0xFF, 0xD0]); // call rax
    // mov rsp, rbx ; restaura o convidado
    c.extend_from_slice(&[0x48, 0x89, 0xDC]);
    c.extend_from_slice(&[
        0x41, 0x5A, 0x41, 0x59, 0x41, 0x58, 0x5A, 0x5E, 0x5F, 0x41, 0x5B, 0x59, 0x5B,
    ]);
    c.extend_from_slice(&LEA_RED_ZONE_CIMA);
    c.extend(troca_de_pilha());
    // Sinal a entregar: `mov rcx, gs:[slot]; jrcxz +1; int3`.
    c.extend_from_slice(&[0x65, 0x48, 0x8B, 0x0C, 0x25]);
    c.extend_from_slice(&entrega::teb_entrega().to_le_bytes());
    c.extend_from_slice(&[0xE3, 1, INT3]);

    // clone(CLONE_THREAD), rt_sigreturn e sigaltstack precisam de registradores que só o int3
    // entrega: `cmp eax, 15; je int3; cmp eax, 131; je int3; cmp eax, 56; jne;
    // test edi, 0x10000; jz; int3; nop; jmp <fim do corpo>`.
    let resto = c.split_off(reloc.len());
    c.extend_from_slice(&[0x83, 0xF8, 15, 0x74, 20]);
    c.extend_from_slice(&[0x3D, 131, 0, 0, 0, 0x74, 13]);
    c.extend_from_slice(&[0x83, 0xF8, 56, 0x75, 15]);
    c.extend_from_slice(&[0xF7, 0xC7, 0x00, 0x00, 0x01, 0x00, 0x74, 7]);
    c.extend_from_slice(&[INT3, NOP, 0xE9]);
    c.extend_from_slice(&(resto.len() as u32).to_le_bytes());
    c.extend(resto);
    c
}

/// Filho de um clone com pilha própria: `mov rcx, gs:[slot]; jrcxz +16; mov rsp, rcx;
/// mov qword gs:[slot], 0`. O syscall do Linux já destrói rcx, e jrcxz não mexe nas flags.
fn troca_de_pilha() -> Vec<u8> {
    let slot = processo::teb_pilha_nova().to_le_bytes();
    let mut c = vec![0x65, 0x48, 0x8B, 0x0C, 0x25];
    c.extend_from_slice(&slot);
    c.extend_from_slice(&[0xE3, 16, 0x48, 0x89, 0xCC, 0x65, 0x48, 0xC7, 0x04, 0x25]);
    c.extend_from_slice(&slot);
    c.extend_from_slice(&[0; 4]);
    c
}

/// Corpo completo: `corpo` seguido de `jmp ret`, para um stub em `at`.
fn finalizar(corpo: &[u8], at: u64, ret: u64) -> Vec<u8> {
    let mut c = corpo.to_vec();
    let jmp_em = at + c.len() as u64;
    let rel = ret as i64 - (jmp_em as i64 + JMP_LEN as i64);
    c.push(0xE9);
    c.extend_from_slice(&(rel as i32).to_le_bytes());
    c
}

/// Reescreve as seções executáveis de uma imagem carregada em `base` e devolve os pontos.
pub fn rewrite(elf: &Elf, base: u64) -> Result<Vec<Instruction>, String> {
    let mut found = Vec::new();
    for seg in elf.segments.iter().filter(|s| s.flags & PF_X != 0) {
        found.extend(rewrite_range(base + seg.vaddr, seg.filesz as usize));
    }
    Ok(found)
}

/// Reescreve `addr..addr+len` (memória RW já preenchida) e devolve os pontos de int3.
pub fn rewrite_range(addr: u64, len: usize) -> Vec<Instruction> {
    // SAFETY: o chamador garante que o intervalo é memória do convidado legível e gravável.
    let code = unsafe { mem::slice(addr, len) }.to_vec();
    let Scan {
        mut traps,
        mut tramps,
    } = scan(&code, addr);
    if !tramps.is_empty() && env::var_os(VAR_SEM_TRAMP).is_none() {
        match instalar(&tramps, addr + len as u64) {
            Some(nos_stubs) => {
                for ins in &traps {
                    trap_in_place(ins.ip(), ins.len());
                }
                // Os dos stubs já nascem com o int3 escrito.
                traps.extend(nos_stubs);
                return traps;
            }
            // Sem espaço perto do código: esses pontos voltam a usar int3.
            None => {
                traps.extend(tramps.iter().map(|t| t.sys));
                tramps.clear();
            }
        }
    } else {
        traps.extend(tramps.iter().map(|t| t.sys));
    }
    for ins in &traps {
        trap_in_place(ins.ip(), ins.len());
    }
    traps
}

/// Reescrita que pode ser desfeita (código gerado pelo programa): só int3, e devolve os bytes
/// originais de cada ponto. Memória RW já preenchida; só valem instruções que começam antes de
/// `ate`.
pub fn pontos(addr: u64, len: usize, ate: u64) -> Vec<(Instruction, Vec<u8>)> {
    // SAFETY: o chamador garante que o intervalo é memória do convidado legível e gravável.
    let code = unsafe { mem::slice(addr, len) }.to_vec();
    let Scan { traps, tramps } = scan(&code, addr);
    traps
        .into_iter()
        .chain(tramps.into_iter().map(|t| t.sys))
        .filter(|i| i.ip() < ate)
        .map(|i| {
            let a = (i.ip() - addr) as usize;
            trap_in_place(i.ip(), i.len());
            (i, code[a..a + i.len()].to_vec())
        })
        .collect()
}

fn trap_in_place(ip: u64, len: usize) {
    // SAFETY: `ip..ip+len` é uma instrução decodificada de um segmento executável
    // que ainda está RW (antes de `image::protect`), então a escrita é válida.
    let dst = unsafe { slice::from_raw_parts_mut(ip as *mut u8, len) };
    dst[0] = INT3;
    dst[1..].fill(NOP);
}

/// Monta os stubs num bloco RX perto de `fim` e troca cada janela por `jmp stub`.
/// Devolve os pontos de int3 que existem dentro dos stubs, ou None (sem alterar código) se não
/// houver bloco ao alcance de todos os pontos.
fn instalar(tramps: &[Tramp], fim: u64) -> Option<Vec<Instruction>> {
    if tramps
        .iter()
        .any(|t| t.corpo.len() + JMP_LEN as usize > STUB_MAX)
    {
        return None;
    }
    let ips: Vec<u64> = tramps.iter().map(|t| t.ip).collect();
    let len = (tramps.len() as u64 * STUB_MAX as u64).next_multiple_of(GRAN);
    let pool = alocar_bloco(len, &ips, fim)?;
    if let Ok(mut b) = BLOCOS.write() {
        b.push((pool, pool + len));
    }
    let mut nos_stubs = Vec::new();
    // O bloco é RW enquanto os stubs são escritos; depois vira RX (W^X).
    for (i, t) in tramps.iter().enumerate() {
        let at = pool + (i * STUB_MAX) as u64;
        let codigo = finalizar(&t.corpo, at, t.ret);
        if t.sys.code() == Code::Syscall {
            // O syscall é a última instrução da janela; antes dele vem o que foi realocado.
            let reloc = t.ret - t.sys.len() as u64 - t.ip;
            let mut ins = t.sys;
            ins.set_ip(at + reloc + INT3_DO_CLONE as u64);
            nos_stubs.push(ins);
            // O int3 de entrega é o último byte do corpo; recomeçar é voltar a este ponto
            // depois das instruções realocadas.
            let mut entrega = Instruction::with_branch(Code::Jmp_rel32_64, at + reloc)
                .expect("jmp com destino de 64 bits");
            entrega.set_ip(at + t.corpo.len() as u64 - 1);
            nos_stubs.push(entrega);
        }
        // SAFETY: `at..at+codigo.len()` está dentro do bloco commitado em RW.
        unsafe { ptr::copy_nonoverlapping(codigo.as_ptr(), at as *mut u8, codigo.len()) };
    }
    let mut old = 0u32;
    // SAFETY: bloco criado por alocar_bloco; VirtualProtect valida o intervalo.
    let ok = unsafe { VirtualProtect(pool as *const _, len as usize, PAGE_EXECUTE_READ, &mut old) };
    if ok == 0 {
        return None;
    }
    let fs = tramps
        .iter()
        .filter(|t| t.sys.segment_prefix() == Register::FS)
        .count();
    trace!(
        "{} trampolins instalados em 0x{pool:x} ({fs} de fs:)",
        tramps.len()
    );
    for (i, t) in tramps.iter().enumerate() {
        let alvo = pool + (i * STUB_MAX) as u64;
        let rel = alvo as i64 - (t.ip as i64 + JMP_LEN as i64);
        let rel = i32::try_from(rel).expect("stub fora de alcance (verificado antes)");
        let janela = (t.ret - t.ip) as usize;
        // SAFETY: `t.ip..t.ret` é a janela de instruções decodificadas, ainda RW.
        unsafe {
            let dst = slice::from_raw_parts_mut(t.ip as *mut u8, janela);
            dst[0] = 0xE9;
            dst[1..5].copy_from_slice(&rel.to_le_bytes());
            dst[5..].fill(NOP);
        }
    }
    Some(nos_stubs)
}

/// Blocos de stubs: código do loader fora de qualquer módulo.
static BLOCOS: std::sync::RwLock<Vec<(u64, u64)>> = std::sync::RwLock::new(Vec::new());

/// `rip` está num trampolim, com o estado do convidado pela metade?
pub fn em_stub(rip: u64) -> bool {
    BLOCOS
        .read()
        .is_ok_and(|b| b.iter().any(|&(ini, fim)| (ini..fim).contains(&rip)))
}

/// Bloco de `len` bytes commitado em RW ao alcance de todos os `ips` e perto de `fim`.
fn alocar_bloco(len: u64, ips: &[u64], fim: u64) -> Option<u64> {
    // 1) Arena: o primeiro espaço livre depois do código, para o salto alcançar.
    if let Ok(at) = mm::reserve_perto(len, fim)
        && ao_alcance(at, ips)
        && mm::commit_rw(at, len).is_ok()
    {
        return Some(at);
    }
    // 2) ET_EXEC (fora da arena): pede o endereço logo após a imagem.
    let hint = fim.next_multiple_of(GRAN);
    // SAFETY: reserva e commit de um intervalo novo; o resultado é checado.
    let p = unsafe {
        VirtualAlloc(
            hint as *const _,
            len as usize,
            MEM_RESERVE | MEM_COMMIT,
            PAGE_READWRITE,
        )
    } as u64;
    if p != 0 {
        image::registra_fixa(p);
    }
    (p == hint && ao_alcance(p, ips)).then_some(p)
}

/// JMP rel32 vai de -2 GB a +2 GB: todos os pontos precisam estar a menos de 2 GB do bloco.
fn ao_alcance(bloco: u64, ips: &[u64]) -> bool {
    ips.iter().all(|&ip| bloco.abs_diff(ip) < 0x7000_0000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn syscall_isolada_vira_site() {
        let sites = sites_in(&[0x0F, 0x05, 0xC3], 0x1000);
        assert_eq!(sites.len(), 1);
        assert_eq!(sites[0].ip(), 0x1000);
        assert_eq!(sites[0].len(), 2);
    }

    #[test]
    fn bytes_0f05_dentro_de_imediato_nao_sao_site() {
        // mov eax, 0x0000050F : B8 0F 05 00 00 (o 0F 05 é imediato, não syscall)
        assert!(sites_in(&[0xB8, 0x0F, 0x05, 0x00, 0x00], 0x1000).is_empty());
    }

    #[test]
    fn acesso_fs_com_base_registrador_continua_site() {
        // mov rax, fs:[rbx] : 64 48 8B 03 (base variável: fica com int3)
        let sites = sites_in(&[0x64, 0x48, 0x8B, 0x03], 0x2000);
        assert_eq!(sites.len(), 1);
        assert_eq!(sites[0].len(), 4);
    }

    #[test]
    fn acesso_fs_absoluto_vira_trampolim_que_le_o_teb() {
        // mov rax, fs:[0x28] : 64 48 8B 04 25 28 00 00 00
        let code = [0x64, 0x48, 0x8B, 0x04, 0x25, 0x28, 0, 0, 0, 0xC3];
        let s = scan(&code, 0x2000);
        assert!(s.traps.is_empty());
        assert_eq!(s.tramps.len(), 1);
        let t = &s.tramps[0];
        assert_eq!(t.ip, 0x2000);
        assert_eq!(t.ret, 0x2009);
        // o corpo carrega a base do TEB (gs:[0x28]) e não usa mais o prefixo fs
        assert!(t.corpo.windows(3).any(|w| w[0] == 0x65 && w[2] == 0x8B));
        assert!(!t.corpo.windows(3).any(|w| w == [0x64, 0x48, 0x8B]));
    }

    #[test]
    fn fs_absoluto_com_alvo_de_salto_dentro_fica_em_int3() {
        // je +1 (alvo = meio do fs:) ; mov rax, fs:[0x28]
        let code = [
            0x74, 0x01, 0x64, 0x48, 0x8B, 0x04, 0x25, 0x28, 0, 0, 0, 0xC3,
        ];
        let s = scan(&code, 0x2000);
        assert!(s.tramps.is_empty());
        assert_eq!(s.traps.len(), 1);
    }

    #[test]
    fn mov_eax_antes_do_syscall_vira_trampolim_com_a_copia() {
        // mov eax, 1 (write) ; syscall ; ret
        let s = scan(&[0xB8, 0x01, 0, 0, 0, 0x0F, 0x05, 0xC3], 0x1000);
        assert!(s.traps.is_empty());
        assert_eq!(s.tramps.len(), 1);
        assert_eq!(s.tramps[0].ip, 0x1000);
        assert_eq!(s.tramps[0].ret, 0x1007);
        assert!(s.tramps[0].corpo.starts_with(&[0xB8, 0x01, 0, 0, 0]));
    }

    #[test]
    fn janela_comeca_no_mov_e_deixa_o_nop_de_fora() {
        // nop ; mov eax, 1 ; syscall: a janela começa no mov (5 bytes); o nop fica de fora.
        let s = scan(&[0x90, 0xB8, 0x01, 0, 0, 0, 0x0F, 0x05], 0x1000);
        assert_eq!(s.tramps.len(), 1);
        assert_eq!(s.tramps[0].ip, 0x1001);
    }

    #[test]
    fn janela_pequena_demais_continua_int3() {
        // nop ; syscall: só 3 bytes disponíveis
        let s = scan(&[0x90, 0x0F, 0x05], 0x1000);
        assert!(s.tramps.is_empty());
        assert_eq!(s.traps.len(), 1);
    }

    #[test]
    fn alvo_de_salto_no_syscall_impede_janela() {
        // je +5 (alvo 0x1007 = syscall) ; mov eax, 1 ; syscall
        let s = scan(&[0x74, 0x05, 0xB8, 0x01, 0, 0, 0, 0x0F, 0x05], 0x1000);
        assert!(s.tramps.is_empty());
        assert_eq!(s.traps.len(), 1);
    }

    #[test]
    fn rip_relativo_na_janela_impede_copia() {
        // lea rax, [rip+0] (48 8D 05 00 00 00 00) ; syscall
        let s = scan(&[0x48, 0x8D, 0x05, 0, 0, 0, 0, 0x0F, 0x05], 0x1000);
        assert!(s.tramps.is_empty());
        assert_eq!(s.traps.len(), 1);
    }

    #[test]
    fn stub_termina_em_jmp_para_o_retorno() {
        let ret = 0x4_0000u64 + 0x100;
        let at = 0x4_0000u64;
        let corpo = corpo_sys(&[0xB8, 0x01, 0, 0, 0]);
        let c = finalizar(&corpo, at, ret);
        assert!(c.len() <= STUB_MAX);
        assert_eq!(&c[..5], &[0xB8, 0x01, 0, 0, 0]);
        let n = c.len();
        assert_eq!(c[n - 5], 0xE9);
        let rel = i32::from_le_bytes([c[n - 4], c[n - 3], c[n - 2], c[n - 1]]) as i64;
        assert_eq!(at as i64 + n as i64 + rel, ret as i64);
    }

    #[test]
    fn trap_substitui_primeiro_byte_e_preenche_com_nop() {
        let mut buf = [0u8; 4];
        trap_in_place(buf.as_mut_ptr() as u64, 3);
        assert_eq!(buf, [INT3, NOP, NOP, 0]);
    }
}
