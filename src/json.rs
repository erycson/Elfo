//! JSON mínimo: o bastante para ler e escrever o manifesto e a configuração de uma imagem OCI.

#[derive(Debug, Clone, PartialEq)]
pub enum J {
    Nulo,
    Bool(bool),
    /// Número, como veio no texto.
    Num(String),
    Texto(String),
    Lista(Vec<J>),
    Obj(Vec<(String, J)>),
}

impl J {
    pub fn get(&self, chave: &str) -> Option<&J> {
        match self {
            J::Obj(m) => m.iter().find(|(k, _)| k == chave).map(|(_, v)| v),
            _ => None,
        }
    }
    pub fn texto(&self) -> Option<&str> {
        match self {
            J::Texto(s) => Some(s),
            _ => None,
        }
    }
    /// A lista; `null` conta como lista vazia (o Docker grava `"Cmd": null`).
    pub fn lista(&self) -> &[J] {
        match self {
            J::Lista(l) => l,
            _ => &[],
        }
    }
    /// `get(chave)` como lista de textos.
    pub fn textos(&self, chave: &str) -> Vec<String> {
        self.get(chave)
            .map(|v| {
                v.lista()
                    .iter()
                    .filter_map(|x| x.texto().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// Texto entre aspas, escapado.
pub fn aspas(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

/// Lista de textos em JSON.
pub fn lista_de_textos(v: &[String]) -> String {
    format!(
        "[{}]",
        v.iter().map(|s| aspas(s)).collect::<Vec<_>>().join(",")
    )
}

pub fn parse(texto: &str) -> Result<J, String> {
    let c: Vec<char> = texto.chars().collect();
    let mut p = 0;
    let v = valor(&c, &mut p, 0)?;
    espacos(&c, &mut p);
    if p != c.len() {
        return Err(format!("json: texto sobrando na posicao {p}"));
    }
    Ok(v)
}

fn espacos(c: &[char], p: &mut usize) {
    while c.get(*p).is_some_and(|x| x.is_whitespace()) {
        *p += 1;
    }
}

fn valor(c: &[char], p: &mut usize, fundo: u32) -> Result<J, String> {
    if fundo > 64 {
        return Err("json: aninhamento demais".to_string());
    }
    espacos(c, p);
    match c.get(*p) {
        Some('{') => {
            *p += 1;
            let mut m = Vec::new();
            loop {
                espacos(c, p);
                match c.get(*p) {
                    Some('}') => {
                        *p += 1;
                        return Ok(J::Obj(m));
                    }
                    Some('"') => {}
                    _ => return Err(format!("json: esperava chave na posicao {p}", p = *p)),
                }
                let k = texto(c, p)?;
                espacos(c, p);
                if c.get(*p) != Some(&':') {
                    return Err("json: esperava :".to_string());
                }
                *p += 1;
                m.push((k, valor(c, p, fundo + 1)?));
                espacos(c, p);
                match c.get(*p) {
                    Some(',') => *p += 1,
                    Some('}') => {}
                    _ => return Err("json: esperava , ou }".to_string()),
                }
            }
        }
        Some('[') => {
            *p += 1;
            let mut l = Vec::new();
            loop {
                espacos(c, p);
                if c.get(*p) == Some(&']') {
                    *p += 1;
                    return Ok(J::Lista(l));
                }
                l.push(valor(c, p, fundo + 1)?);
                espacos(c, p);
                match c.get(*p) {
                    Some(',') => *p += 1,
                    Some(']') => {}
                    _ => return Err("json: esperava , ou ]".to_string()),
                }
            }
        }
        Some('"') => Ok(J::Texto(texto(c, p)?)),
        Some(_) => {
            let ini = *p;
            while c
                .get(*p)
                .is_some_and(|x| !x.is_whitespace() && !",]}".contains(*x))
            {
                *p += 1;
            }
            let t: String = c[ini..*p].iter().collect();
            match t.as_str() {
                "null" => Ok(J::Nulo),
                "true" => Ok(J::Bool(true)),
                "false" => Ok(J::Bool(false)),
                n if n.parse::<f64>().is_ok() => Ok(J::Num(t)),
                _ => Err(format!("json: valor invalido: {t}")),
            }
        }
        None => Err("json: fim inesperado".to_string()),
    }
}

fn hex4(c: &[char], p: &mut usize) -> Result<u32, String> {
    let s: String = c
        .get(*p..*p + 4)
        .ok_or("json: \\u incompleto")?
        .iter()
        .collect();
    *p += 4;
    u32::from_str_radix(&s, 16).map_err(|_| "json: \\u invalido".to_string())
}

fn texto(c: &[char], p: &mut usize) -> Result<String, String> {
    *p += 1;
    let mut s = String::new();
    while let Some(&ch) = c.get(*p) {
        *p += 1;
        match ch {
            '"' => return Ok(s),
            '\\' => {
                let e = *c.get(*p).ok_or("json: escape incompleto")?;
                *p += 1;
                match e {
                    'n' => s.push('\n'),
                    't' => s.push('\t'),
                    'r' => s.push('\r'),
                    'b' => s.push('\u{8}'),
                    'f' => s.push('\u{c}'),
                    '"' | '\\' | '/' => s.push(e),
                    'u' => {
                        let mut u = hex4(c, p)?;
                        if (0xD800..0xDC00).contains(&u)
                            && c.get(*p) == Some(&'\\')
                            && c.get(*p + 1) == Some(&'u')
                        {
                            *p += 2;
                            let baixo = hex4(c, p)?;
                            u = 0x10000 + ((u - 0xD800) << 10) + baixo.wrapping_sub(0xDC00);
                        }
                        s.push(char::from_u32(u).unwrap_or('\u{fffd}'));
                    }
                    outro => return Err(format!("json: escape desconhecido: \\{outro}")),
                }
            }
            ch => s.push(ch),
        }
    }
    Err("json: texto sem fechar".to_string())
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn le_e_escreve() {
        let j = parse(r#"{"a":[1,"x\né😀",null,true],"b":{"c":"d"},"n":null}"#).unwrap();
        assert_eq!(j.get("a").unwrap().lista().len(), 4);
        assert_eq!(j.get("a").unwrap().lista()[1].texto(), Some("x\né😀"));
        assert_eq!(j.get("b").unwrap().get("c").unwrap().texto(), Some("d"));
        assert!(j.get("n").unwrap().lista().is_empty());
        assert_eq!(
            parse(&aspas("a\"b\\c\n\u{1}")).unwrap(),
            J::Texto("a\"b\\c\n\u{1}".to_string())
        );
        for ruim in ["{", "[1,]x", "{\"a\" 1}", "\"abc", "nulo"] {
            assert!(parse(ruim).is_err(), "{ruim}");
        }
    }
}
