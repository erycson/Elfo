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
fn u16at(d: &[u8], o: u64) -> Result<u16, String> { Ok(u16::from_le_bytes(rd(d, o)?)) }
fn u32at(d: &[u8], o: u64) -> Result<u32, String> { Ok(u32::from_le_bytes(rd(d, o)?)) }
fn u64at(d: &[u8], o: u64) -> Result<u64, String> { Ok(u64::from_le_bytes(rd(d, o)?)) }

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
        return Err(format!("arquitetura e_machine={machine:#x}: so x86-64 (0x3e)"));
    }
    if e_type != 2 {
        return Err(format!(
            "e_type={e_type}: nesta etapa so ET_EXEC estatico (PIE/ET_DYN ainda nao)"
        ));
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
                if offset.checked_add(filesz).is_none_or(|e| e > d.len() as u64) {
                    return Err(format!("segmento em 0x{vaddr:x} passa do fim do arquivo"));
                }
                segments.push(Segment { offset, vaddr, filesz, memsz, flags });
            }
            PT_PHDR => phdr_vaddr = Some(vaddr),
            PT_INTERP => {
                return Err("binario dinamico (PT_INTERP): ainda nao suportado neste degrau".into())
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
    Ok(Elf { entry, phdr_vaddr, phnum, segments })
}
