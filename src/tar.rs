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

fn texto_de(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

/// Lê todas as entradas de um tar (ustar, pax e nomes longos do GNU).
pub fn le(b: &[u8]) -> Result<Vec<Item>, String> {
    let mut itens = Vec::new();
    let mut arq = ::tar::Archive::new(b);
    for e in arq.entries().map_err(|e| format!("tar: {e}"))? {
        let mut e = e.map_err(|e| format!("tar: {e}"))?;
        let h = e.header();
        let tipo = h.entry_type().as_byte();
        let mut item = Item {
            caminho: texto_de(&e.path_bytes()),
            tipo: if tipo == 0 { ARQUIVO } else { tipo },
            mode: h.mode().map_err(|e| format!("tar: {e}"))?,
            uid: h.uid().map_err(|e| format!("tar: {e}"))? as u32,
            gid: h.gid().map_err(|e| format!("tar: {e}"))? as u32,
            alvo: e
                .link_name_bytes()
                .map(|a| texto_de(&a))
                .unwrap_or_default(),
            dados: Vec::new(),
        };
        // uid e gid grandes demais para o octal vêm no cabeçalho pax.
        if let Some(ext) = e.pax_extensions().map_err(|e| format!("tar: {e}"))? {
            for x in ext.flatten() {
                let v = x.value().ok().and_then(|v| v.parse::<u32>().ok());
                match (x.key().unwrap_or(""), v) {
                    ("uid", Some(v)) => item.uid = v,
                    ("gid", Some(v)) => item.gid = v,
                    _ => {}
                }
            }
        }
        std::io::Read::read_to_end(&mut e, &mut item.dados).map_err(|e| format!("tar: {e}"))?;
        itens.push(item);
    }
    Ok(itens)
}

/// Monta um tar em memória. O tempo de modificação é sempre zero: a mesma entrada gera os
/// mesmos bytes (e o mesmo digest).
pub struct Escritor(::tar::Builder<Vec<u8>>);

impl Default for Escritor {
    fn default() -> Self {
        let mut b = ::tar::Builder::new(Vec::new());
        b.mode(::tar::HeaderMode::Deterministic);
        Escritor(b)
    }
}

impl Escritor {
    pub fn escreve(&mut self, i: &Item) {
        let mut h = ::tar::Header::new_ustar();
        h.set_entry_type(::tar::EntryType::new(i.tipo));
        h.set_mode(i.mode & 0o7777);
        h.set_mtime(0);
        let grande = |v: u32| v > 0o777_7777;
        if grande(i.uid) || grande(i.gid) {
            let mut ext = Vec::new();
            if grande(i.uid) {
                ext.push(("uid", i.uid.to_string()));
            }
            if grande(i.gid) {
                ext.push(("gid", i.gid.to_string()));
            }
            self.0
                .append_pax_extensions(ext.iter().map(|(k, v)| (*k, v.as_bytes())))
                .expect("escrever em memoria");
        }
        h.set_uid(u64::from(i.uid.min(0o777_7777)));
        h.set_gid(u64::from(i.gid.min(0o777_7777)));
        h.set_size(if i.tipo == ARQUIVO {
            i.dados.len() as u64
        } else {
            0
        });
        match i.tipo {
            LINK | HARDLINK => self.0.append_link(&mut h, &i.caminho, &i.alvo),
            ARQUIVO => self.0.append_data(&mut h, &i.caminho, i.dados.as_slice()),
            _ => self.0.append_data(&mut h, &i.caminho, std::io::empty()),
        }
        .expect("escrever em memoria");
    }

    /// Fim do arquivo: dois blocos zerados.
    pub fn fecha(self) -> Vec<u8> {
        self.0.into_inner().expect("escrever em memoria")
    }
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

    fn monta(itens: &[Item]) -> Vec<u8> {
        let mut e = Escritor::default();
        for i in itens {
            e.escreve(i);
        }
        e.fecha()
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
        let mut t = monta(&itens);
        assert_eq!(t.len() % 512, 0);
        assert_eq!(le(&t).unwrap(), itens);
        // Igual de novo, byte a byte: o digest da camada é estável.
        assert_eq!(t, monta(&itens));
        // Um bit trocado no cabeçalho quebra a soma.
        t[10] ^= 1;
        assert!(le(&t).is_err());
    }
}
