//! Arquivos tar (ustar, com os cabeçalhos pax e GNU de nome longo): é o formato das camadas
//! de uma imagem OCI e do contêiner que as guarda.

/// Uma entrada de tar.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Item {
    pub caminho: String,
    /// Tipo: `b'0'` arquivo, `b'5'` diretório, `b'2'` link simbólico, `b'1'` hardlink...
    pub tipo: u8,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    /// Alvo do link (simbólico ou hardlink).
    pub alvo: String,
    pub dados: Vec<u8>,
}

pub const ARQUIVO: u8 = b'0';
pub const HARDLINK: u8 = b'1';
pub const LINK: u8 = b'2';
pub const DIR: u8 = b'5';

fn octal(campo: &[u8]) -> Result<u64, String> {
    // Base 256 (bit alto ligado) para valores que não cabem em octal.
    if campo.first().is_some_and(|b| b & 0x80 != 0) {
        let mut v = u64::from(campo[0] & 0x7f);
        for &b in &campo[1..] {
            v = v.checked_mul(256).ok_or("tar: numero grande demais")? | u64::from(b);
        }
        return Ok(v);
    }
    let t: String = campo
        .iter()
        .take_while(|&&b| b != 0)
        .map(|&b| b as char)
        .collect();
    let t = t.trim();
    if t.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(t, 8).map_err(|_| format!("tar: numero octal invalido: {t:?}"))
}

fn texto(campo: &[u8]) -> String {
    let fim = campo.iter().position(|&b| b == 0).unwrap_or(campo.len());
    String::from_utf8_lossy(&campo[..fim]).into_owned()
}

/// Registros pax: `<tamanho> chave=valor\n`.
fn pax(dados: &[u8]) -> Result<Vec<(String, String)>, String> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < dados.len() {
        let esp = dados[i..]
            .iter()
            .position(|&b| b == b' ')
            .ok_or("tar: registro pax invalido")?;
        let n: usize = std::str::from_utf8(&dados[i..i + esp])
            .ok()
            .and_then(|s| s.parse().ok())
            .ok_or("tar: tamanho pax invalido")?;
        if n < esp + 2 || i + n > dados.len() {
            return Err("tar: registro pax truncado".to_string());
        }
        let corpo = &dados[i + esp + 1..i + n - 1];
        let eq = corpo
            .iter()
            .position(|&b| b == b'=')
            .ok_or("tar: registro pax sem =")?;
        out.push((
            String::from_utf8_lossy(&corpo[..eq]).into_owned(),
            String::from_utf8_lossy(&corpo[eq + 1..]).into_owned(),
        ));
        i += n;
    }
    Ok(out)
}

/// Lê todas as entradas de um tar.
pub fn le(b: &[u8]) -> Result<Vec<Item>, String> {
    let mut itens = Vec::new();
    let mut pos = 0;
    let (mut longo_nome, mut longo_alvo): (Option<String>, Option<String>) = (None, None);
    let mut extra: Vec<(String, String)> = Vec::new();
    while pos + 512 <= b.len() {
        let h = &b[pos..pos + 512];
        pos += 512;
        if h.iter().all(|&x| x == 0) {
            break;
        }
        let soma: u32 = h
            .iter()
            .enumerate()
            .map(|(i, &x)| {
                if (148..156).contains(&i) {
                    32
                } else {
                    u32::from(x)
                }
            })
            .sum();
        if u64::from(soma) != octal(&h[148..156])? {
            return Err("tar: soma de verificacao invalida".to_string());
        }
        let mut tam = octal(&h[124..136])?;
        let tipo = if h[156] == 0 { ARQUIVO } else { h[156] };
        let mut caminho = texto(&h[0..100]);
        if &h[257..262] == b"ustar" && h[345] != 0 {
            caminho = format!("{}/{caminho}", texto(&h[345..500]));
        }
        let mut item = Item {
            caminho,
            tipo,
            mode: octal(&h[100..108])? as u32,
            uid: octal(&h[108..116])? as u32,
            gid: octal(&h[116..124])? as u32,
            alvo: texto(&h[157..257]),
            dados: Vec::new(),
        };
        for (k, v) in extra.drain(..) {
            match k.as_str() {
                "path" => item.caminho = v,
                "linkpath" => item.alvo = v,
                "size" => tam = v.parse().map_err(|_| "tar: size pax invalido")?,
                "uid" => item.uid = v.parse().map_err(|_| "tar: uid pax invalido")?,
                "gid" => item.gid = v.parse().map_err(|_| "tar: gid pax invalido")?,
                _ => {}
            }
        }
        if let Some(n) = longo_nome.take() {
            item.caminho = n;
        }
        if let Some(a) = longo_alvo.take() {
            item.alvo = a;
        }
        let tam = usize::try_from(tam).map_err(|_| "tar: entrada grande demais")?;
        let fim = pos
            .checked_add(tam)
            .filter(|&f| f <= b.len())
            .ok_or("tar: truncado")?;
        let corpo = &b[pos..fim];
        pos = fim.next_multiple_of(512);
        match tipo {
            b'x' => extra = pax(corpo)?,
            b'g' => {}
            b'L' => longo_nome = Some(texto(corpo)),
            b'K' => longo_alvo = Some(texto(corpo)),
            _ => {
                item.dados = corpo.to_vec();
                itens.push(item);
            }
        }
    }
    Ok(itens)
}

fn poe_octal(h: &mut [u8], v: u64) {
    let n = h.len() - 1;
    let t = format!("{v:0n$o}");
    h[..n].copy_from_slice(&t.as_bytes()[t.len() - n..]);
    h[n] = 0;
}

fn cabecalho(out: &mut Vec<u8>, i: &Item, tam: u64) {
    let (nome, tipo, mode, uid, gid, alvo) = (
        i.caminho.as_str(),
        i.tipo,
        i.mode,
        i.uid,
        i.gid,
        i.alvo.as_str(),
    );
    let mut h = [0u8; 512];
    let n = nome.len().min(100);
    h[..n].copy_from_slice(&nome.as_bytes()[..n]);
    poe_octal(&mut h[100..108], u64::from(mode & 0o7777));
    poe_octal(&mut h[108..116], u64::from(uid.min(0o777_7777)));
    poe_octal(&mut h[116..124], u64::from(gid.min(0o777_7777)));
    poe_octal(&mut h[124..136], tam);
    poe_octal(&mut h[136..148], 0);
    h[156] = tipo;
    let a = alvo.len().min(100);
    h[157..157 + a].copy_from_slice(&alvo.as_bytes()[..a]);
    h[257..263].copy_from_slice(b"ustar\0");
    h[263..265].copy_from_slice(b"00");
    h[148..156].fill(b' ');
    let soma: u32 = h.iter().map(|&x| u32::from(x)).sum();
    let s = format!("{soma:06o}\0 ");
    h[148..156].copy_from_slice(s.as_bytes());
    out.extend_from_slice(&h);
}

fn registro_pax(chave: &str, valor: &str) -> Vec<u8> {
    // O tamanho conta os dígitos dele mesmo.
    let base = chave.len() + valor.len() + 3;
    let mut total = base + base.to_string().len();
    if total.to_string().len() != base.to_string().len() {
        total = base + total.to_string().len();
    }
    format!("{total} {chave}={valor}\n").into_bytes()
}

fn bloco(out: &mut Vec<u8>, dados: &[u8]) {
    out.extend_from_slice(dados);
    out.resize(out.len().next_multiple_of(512), 0);
}

/// Acrescenta uma entrada. Nome ou alvo com mais de 100 bytes vão num cabeçalho pax. O tempo de
/// modificação é sempre zero: a mesma entrada gera os mesmos bytes (e o mesmo digest).
pub fn escreve(out: &mut Vec<u8>, i: &Item) {
    let mut pax_dados = Vec::new();
    if i.caminho.len() > 100 {
        pax_dados.extend(registro_pax("path", &i.caminho));
    }
    if i.alvo.len() > 100 {
        pax_dados.extend(registro_pax("linkpath", &i.alvo));
    }
    if i.uid > 0o777_7777 {
        pax_dados.extend(registro_pax("uid", &i.uid.to_string()));
    }
    if i.gid > 0o777_7777 {
        pax_dados.extend(registro_pax("gid", &i.gid.to_string()));
    }
    if !pax_dados.is_empty() {
        let ph = Item {
            caminho: "PaxHeader".into(),
            tipo: b'x',
            mode: 0o644,
            ..Item::default()
        };
        cabecalho(out, &ph, pax_dados.len() as u64);
        bloco(out, &pax_dados);
    }
    let tam = if matches!(i.tipo, ARQUIVO) {
        i.dados.len() as u64
    } else {
        0
    };
    cabecalho(out, i, tam);
    if tam > 0 {
        bloco(out, &i.dados);
    }
}

/// Fim do arquivo: dois blocos zerados.
pub fn fecha(out: &mut Vec<u8>) {
    out.resize(out.len() + 1024, 0);
}

#[cfg(test)]
mod testes {
    use super::*;

    fn item(caminho: &str, tipo: u8, mode: u32, dados: &[u8], alvo: &str) -> Item {
        Item {
            caminho: caminho.into(),
            tipo,
            mode,
            uid: 1000,
            gid: 100,
            alvo: alvo.into(),
            dados: dados.to_vec(),
        }
    }

    #[test]
    fn escreve_e_le_inclusive_nomes_longos() {
        let longo = format!("{}/arquivo", "d".repeat(150));
        let alvo_longo = "a".repeat(130);
        let itens = vec![
            item("bin/", DIR, 0o755, b"", ""),
            item("bin/app", ARQUIVO, 0o4755, &[7u8; 700], ""),
            item("bin/vazio", ARQUIVO, 0o600, b"", ""),
            item("bin/ln", LINK, 0o777, b"", "app"),
            item(&longo, ARQUIVO, 0o644, b"x", ""),
            item("bin/ln2", LINK, 0o777, b"", &alvo_longo),
        ];
        let mut t = Vec::new();
        for i in &itens {
            escreve(&mut t, i);
        }
        fecha(&mut t);
        assert_eq!(t.len() % 512, 0);
        assert_eq!(le(&t).unwrap(), itens);
        // Igual de novo, byte a byte: o digest da camada é estável.
        let mut t2 = Vec::new();
        for i in &itens {
            escreve(&mut t2, i);
        }
        fecha(&mut t2);
        assert_eq!(t, t2);
        // Um bit trocado no cabeçalho quebra a soma.
        t[10] ^= 1;
        assert!(le(&t).is_err());
    }
}
