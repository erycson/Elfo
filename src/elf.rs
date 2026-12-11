//! Leitura do cabeçalho ELF64 e dos program headers (segmentos PT_LOAD).

pub const PT_LOAD: u32 = 1;
pub const PT_INTERP: u32 = 3;
pub const PT_PHDR: u32 = 6;
pub const PF_X: u32 = 1;
pub const PF_W: u32 = 2;
pub const PF_R: u32 = 4;

#[derive(Debug, Clone, Copy)]
pub struct Segment {
    pub offset: u64,
    pub vaddr: u64,
    pub filesz: u64,
    pub memsz: u64,
    pub flags: u32,
}

pub struct Elf {
    /// true para ET_DYN (PIE ou ld.so): a carga escolhe a base.
    dynamic: bool,
    /// Caminho do interpretador (PT_INTERP), sem o NUL final.
    pub interp: Option<String>,
    /// Endereço de entrada relativo à base da imagem.
    pub entry: u64,
    /// Endereço virtual da tabela de program headers (vai no AT_PHDR).
    pub phdr_vaddr: u64,
    pub phnum: u64,
    pub segments: Vec<Segment>,
}

fn rd<const N: usize>(d: &[u8], o: u64) -> Result<[u8; N], String> {
    let o = o as usize;
    d.get(o..o + N)
        .map(|s| s.try_into().unwrap())
        .ok_or_else(|| format!("arquivo truncado na posicao 0x{o:x}"))
}
fn u16at(d: &[u8], o: u64) -> Result<u16, String> {
    Ok(u16::from_le_bytes(rd(d, o)?))
}
fn u32at(d: &[u8], o: u64) -> Result<u32, String> {
    Ok(u32::from_le_bytes(rd(d, o)?))
}
fn u64at(d: &[u8], o: u64) -> Result<u64, String> {
    Ok(u64::from_le_bytes(rd(d, o)?))
}

impl Elf {
    pub fn is_dyn(&self) -> bool {
        self.dynamic
    }
}

/// Fim exclusivo de [offset, offset+len) se couber no arquivo.
fn offset_of(d: &[u8], offset: u64, len: u64) -> Result<usize, String> {
    match offset.checked_add(len) {
        Some(e) if e <= d.len() as u64 => Ok(e as usize),
        _ => Err(format!("campo em 0x{offset:x} passa do fim do arquivo")),
    }
}

pub fn parse(d: &[u8]) -> Result<Elf, String> {
    if d.len() < 64 || !d.starts_with(b"\x7fELF") {
        return Err("o arquivo nao e ELF".into());
    }
    if d[4] != 2 {
        return Err("so ELF de 64 bits (ELFCLASS64) e suportado".into());
    }
    if d[5] != 1 {
        return Err("so ELF little-endian e suportado".into());
    }
    let e_type = u16at(d, 16)?;
    let machine = u16at(d, 18)?;
    if machine != 0x3e {
        return Err(format!(
            "arquitetura e_machine={machine:#x}: so x86-64 (0x3e)"
        ));
    }
    if e_type != 2 && e_type != 3 {
        return Err(format!("e_type={e_type}: so ET_EXEC (2) e ET_DYN (3)"));
    }
    let entry = u64at(d, 24)?;
    let phoff = u64at(d, 32)?;
    let phentsize = u16at(d, 54)?;
    let phnum = u16at(d, 56)? as u64;
    if phentsize != 56 {
        return Err(format!("e_phentsize={phentsize}, esperado 56"));
    }

    let mut segments = Vec::new();
    let mut phdr_vaddr = None;
    let mut interp = None;
    for i in 0..phnum {
        let o = phoff + i * 56;
        let p_type = u32at(d, o)?;
        let flags = u32at(d, o + 4)?;
        let offset = u64at(d, o + 8)?;
        let vaddr = u64at(d, o + 16)?;
        let filesz = u64at(d, o + 32)?;
        let memsz = u64at(d, o + 40)?;
        match p_type {
            PT_LOAD => {
                if filesz > memsz {
                    return Err(format!("segmento em 0x{vaddr:x}: filesz > memsz"));
                }
                if offset
                    .checked_add(filesz)
                    .is_none_or(|e| e > d.len() as u64)
                {
                    return Err(format!("segmento em 0x{vaddr:x} passa do fim do arquivo"));
                }
                segments.push(Segment {
                    offset,
                    vaddr,
                    filesz,
                    memsz,
                    flags,
                });
            }
            PT_PHDR => phdr_vaddr = Some(vaddr),
            PT_INTERP => {
                let end = offset_of(d, offset, filesz)?;
                let raw = &d[offset as usize..end];
                let nul = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
                interp = Some(String::from_utf8_lossy(&raw[..nul]).into_owned());
            }
            _ => {}
        }
    }
    if segments.is_empty() {
        return Err("nenhum segmento PT_LOAD".into());
    }
    let phdr_vaddr = match phdr_vaddr {
        Some(v) => v,
        None => segments
            .iter()
            .find(|s| phoff >= s.offset && phoff < s.offset + s.filesz)
            .map(|s| s.vaddr + (phoff - s.offset))
            .ok_or("tabela de program headers fora dos segmentos PT_LOAD")?,
    };
    Ok(Elf {
        dynamic: e_type == 3,
        interp,
        entry,
        phdr_vaddr,
        phnum,
        segments,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ELF64 mínimo com um program header do tipo `p_type`.
    fn elf_with(e_type: u16, machine: u16, p_type: u32) -> Vec<u8> {
        let mut d = vec![0u8; 64 + 56];
        d[..4].copy_from_slice(b"ELF");
        d[4] = 2; // ELFCLASS64
        d[5] = 1; // little-endian
        d[16..18].copy_from_slice(&e_type.to_le_bytes());
        d[18..20].copy_from_slice(&machine.to_le_bytes());
        d[24..32].copy_from_slice(&0x40_1000u64.to_le_bytes()); // e_entry
        d[32..40].copy_from_slice(&64u64.to_le_bytes()); // e_phoff
        d[54..56].copy_from_slice(&56u16.to_le_bytes()); // e_phentsize
        d[56..58].copy_from_slice(&1u16.to_le_bytes()); // e_phnum
        let ph = 64;
        d[ph..ph + 4].copy_from_slice(&p_type.to_le_bytes());
        d[ph + 4..ph + 8].copy_from_slice(&(PF_R | PF_X).to_le_bytes());
        d[ph + 8..ph + 16].copy_from_slice(&0u64.to_le_bytes()); // p_offset
        d[ph + 16..ph + 24].copy_from_slice(&0x40_0000u64.to_le_bytes()); // p_vaddr
        d[ph + 32..ph + 40].copy_from_slice(&120u64.to_le_bytes()); // p_filesz
        d[ph + 40..ph + 48].copy_from_slice(&120u64.to_le_bytes()); // p_memsz
        d
    }

    #[test]
    fn aceita_et_exec_x86_64_com_pt_load() {
        let elf = parse(&elf_with(2, 0x3e, PT_LOAD)).unwrap();
        assert_eq!(elf.entry, 0x40_1000);
        assert_eq!(elf.segments.len(), 1);
        assert_eq!(elf.segments[0].vaddr, 0x40_0000);
        assert_eq!(elf.phdr_vaddr, 0x40_0040);
    }

    #[test]
    fn rejeita_arquitetura_que_nao_e_x86_64() {
        let err = parse(&elf_with(2, 0xB7, PT_LOAD)).err().unwrap();
        assert!(err.contains("x86-64"), "{err}");
    }

    #[test]
    fn aceita_et_dyn_e_marca_como_dinamico() {
        let elf = parse(&elf_with(3, 0x3e, PT_LOAD)).unwrap();
        assert!(elf.is_dyn());
    }

    #[test]
    fn rejeita_tipo_relocavel_sem_pt_load_util() {
        let err = parse(&elf_with(1, 0x3e, PT_LOAD)).err().unwrap();
        assert!(err.contains("e_type"), "{err}");
    }

    #[test]
    fn pt_interp_vira_caminho_do_interpretador() {
        // Duas entradas: PT_LOAD (o proprio cabecalho) e PT_INTERP apontando para "/lib/x".
        let mut d = elf_with(3, 0x3e, PT_LOAD);
        d[56..58].copy_from_slice(&2u16.to_le_bytes()); // e_phnum = 2
        d.resize(256, 0);
        d[200..207].copy_from_slice(b"/lib/x\0");
        let ph = 64 + 56;
        d[ph..ph + 4].copy_from_slice(&PT_INTERP.to_le_bytes());
        d[ph + 8..ph + 16].copy_from_slice(&200u64.to_le_bytes());
        d[ph + 32..ph + 40].copy_from_slice(&7u64.to_le_bytes());
        d[ph + 40..ph + 48].copy_from_slice(&7u64.to_le_bytes());
        let elf = parse(&d).unwrap();
        assert_eq!(elf.interp.as_deref(), Some("/lib/x"));
    }

    #[test]
    fn rejeita_arquivo_que_nao_e_elf() {
        assert!(parse(b"MZ not elf at all, just some bytes padding padding padding padding padding padding padding").is_err());
    }

    #[test]
    fn rejeita_segmento_alem_do_fim_do_arquivo() {
        let mut d = elf_with(2, 0x3e, PT_LOAD);
        d[64 + 8..64 + 16].copy_from_slice(&10_000u64.to_le_bytes()); // p_offset
        assert!(parse(&d).is_err());
    }
}
