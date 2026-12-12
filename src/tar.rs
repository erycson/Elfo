//! Arquivos tar (ustar, com os cabeçalhos pax e GNU de nome longo): é o formato das camadas
//! de uma imagem OCI e do contêiner que as guarda.

/// Uma entrada de tar.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Item {
    pub path: String,
    /// Tipo: `b'0'` arquivo, `b'5'` diretório, `b'2'` link simbólico, `b'1'` hardlink...
    pub kind: u8,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    /// Alvo do link (simbólico ou hardlink).
    pub target: String,
    pub data: Vec<u8>,
}

pub const FILE: u8 = b'0';
pub const HARDLINK: u8 = b'1';
pub const LINK: u8 = b'2';
pub const DIR: u8 = b'5';

fn text_of(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

/// Lê todas as entradas de um tar (ustar, pax e nomes longos do GNU).
pub fn read(b: &[u8]) -> Result<Vec<Item>, String> {
    let mut items = Vec::new();
    let mut file = ::tar::Archive::new(b);
    for e in file.entries().map_err(|e| format!("tar: {e}"))? {
        let mut e = e.map_err(|e| format!("tar: {e}"))?;
        let h = e.header();
        let kind = h.entry_type().as_byte();
        let mut item = Item {
            path: text_of(&e.path_bytes()),
            kind: if kind == 0 { FILE } else { kind },
            mode: h.mode().map_err(|e| format!("tar: {e}"))?,
            uid: h.uid().map_err(|e| format!("tar: {e}"))? as u32,
            gid: h.gid().map_err(|e| format!("tar: {e}"))? as u32,
            target: e.link_name_bytes().map(|a| text_of(&a)).unwrap_or_default(),
            data: Vec::new(),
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
        std::io::Read::read_to_end(&mut e, &mut item.data).map_err(|e| format!("tar: {e}"))?;
        items.push(item);
    }
    Ok(items)
}

/// Monta um tar em memória. O tempo de modificação é sempre zero: a mesma entrada gera os
/// mesmos bytes (e o mesmo digest).
pub struct Writer(::tar::Builder<Vec<u8>>);

impl Default for Writer {
    fn default() -> Self {
        let mut b = ::tar::Builder::new(Vec::new());
        b.mode(::tar::HeaderMode::Deterministic);
        Writer(b)
    }
}

impl Writer {
    pub fn write(&mut self, i: &Item) {
        let mut h = ::tar::Header::new_ustar();
        h.set_entry_type(::tar::EntryType::new(i.kind));
        h.set_mode(i.mode & 0o7777);
        h.set_mtime(0);
        let big = |v: u32| v > 0o777_7777;
        if big(i.uid) || big(i.gid) {
            let mut ext = Vec::new();
            if big(i.uid) {
                ext.push(("uid", i.uid.to_string()));
            }
            if big(i.gid) {
                ext.push(("gid", i.gid.to_string()));
            }
            self.0
                .append_pax_extensions(ext.iter().map(|(k, v)| (*k, v.as_bytes())))
                .expect("escrever em memoria");
        }
        h.set_uid(u64::from(i.uid.min(0o777_7777)));
        h.set_gid(u64::from(i.gid.min(0o777_7777)));
        h.set_size(if i.kind == FILE {
            i.data.len() as u64
        } else {
            0
        });
        match i.kind {
            LINK | HARDLINK => self.0.append_link(&mut h, &i.path, &i.target),
            FILE => self.0.append_data(&mut h, &i.path, i.data.as_slice()),
            _ => self.0.append_data(&mut h, &i.path, std::io::empty()),
        }
        .expect("escrever em memoria");
    }

    /// Fim do arquivo: dois blocos zerados.
    pub fn close(self) -> Vec<u8> {
        self.0.into_inner().expect("escrever em memoria")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(path: &str, kind: u8, mode: u32, data: &[u8], target: &str) -> Item {
        Item {
            path: path.into(),
            kind,
            mode,
            uid: 1000,
            gid: 100,
            target: target.into(),
            data: data.to_vec(),
        }
    }

    fn mount(items: &[Item]) -> Vec<u8> {
        let mut e = Writer::default();
        for i in items {
            e.write(i);
        }
        e.close()
    }

    #[test]
    fn writes_and_reads_including_long_names() {
        let long = format!("{}/arquivo", "d".repeat(150));
        let target_long = "a".repeat(130);
        let items = vec![
            item("bin/", DIR, 0o755, b"", ""),
            item("bin/app", FILE, 0o4755, &[7u8; 700], ""),
            item("bin/vazio", FILE, 0o600, b"", ""),
            item("bin/ln", LINK, 0o777, b"", "app"),
            item(&long, FILE, 0o644, b"x", ""),
            item("bin/ln2", LINK, 0o777, b"", &target_long),
        ];
        let mut t = mount(&items);
        assert_eq!(t.len() % 512, 0);
        assert_eq!(read(&t).unwrap(), items);
        // Igual de novo, byte a byte: o digest da camada é estável.
        assert_eq!(t, mount(&items));
        // Um bit trocado no cabeçalho quebra a soma.
        t[10] ^= 1;
        assert!(read(&t).is_err());
    }
}
