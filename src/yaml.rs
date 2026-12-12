//! Leitor de um subconjunto de YAML, o bastante para um arquivo do Compose.
//!
//! Aceita mapas e listas em bloco, mapas e listas em fluxo (`[a, b]`, `{k: v}`), escalares
//! simples e entre aspas (simples ou duplas) e comentários. Não aceita âncoras, tags, vários
//! documentos nem escalares em bloco (`|` e `>`): recusa com erro claro em vez de ignorar.
//! Todo escalar chega como texto; quem consome decide se é número ou booleano.

#[derive(Debug, Clone, PartialEq)]
pub enum Valor {
    Escalar(String),
    Lista(Vec<Valor>),
    Mapa(Vec<(String, Valor)>),
}

impl Valor {
    pub fn texto(&self) -> Option<&str> {
        match self {
            Valor::Escalar(s) => Some(s),
            _ => None,
        }
    }
    pub fn lista(&self) -> Option<&[Valor]> {
        match self {
            Valor::Lista(l) => Some(l),
            _ => None,
        }
    }
    pub fn mapa(&self) -> Option<&[(String, Valor)]> {
        match self {
            Valor::Mapa(m) => Some(m),
            _ => None,
        }
    }
}

struct Linha {
    indent: usize,
    texto: String,
    n: usize,
}

/// Remove o comentário (`#` no começo ou depois de espaço, fora de aspas) e os espaços do fim.
fn sem_comentario(s: &str) -> String {
    let mut aspas: Option<char> = None;
    let mut anterior = ' ';
    let mut fim = s.len();
    for (i, c) in s.char_indices() {
        match aspas {
            Some(q) => {
                if c == q {
                    aspas = None;
                }
            }
            None => {
                if (c == '"' || c == '\'') && (anterior == ' ' || "[{,:".contains(anterior)) {
                    aspas = Some(c);
                } else if c == '#' && anterior == ' ' {
                    fim = i;
                    break;
                }
            }
        }
        anterior = c;
    }
    s[..fim].trim_end().to_string()
}

fn linhas(texto: &str) -> Result<Vec<Linha>, String> {
    let mut out = Vec::new();
    for (i, bruta) in texto.lines().enumerate() {
        let n = i + 1;
        let bruta = bruta.trim_start_matches('\u{feff}');
        let sem = sem_comentario(bruta);
        let t = sem.trim_start();
        if t.is_empty() {
            continue;
        }
        let indent = sem.len() - t.len();
        if sem[..indent].contains('\t') {
            return Err(format!("linha {n}: tabulação na indentação"));
        }
        if t == "---" || t == "..." {
            if out.is_empty() && t == "---" {
                continue;
            }
            return Err(format!("linha {n}: só um documento é suportado"));
        }
        out.push(Linha {
            indent,
            texto: t.to_string(),
            n,
        });
    }
    Ok(out)
}

/// Lê um documento YAML.
pub fn parse(texto: &str) -> Result<Valor, String> {
    let mut p = Parser {
        l: linhas(texto)?,
        i: 0,
    };
    if p.l.is_empty() {
        return Ok(Valor::Mapa(Vec::new()));
    }
    let indent = p.l[0].indent;
    let v = p.bloco(indent)?;
    if let Some(l) = p.l.get(p.i) {
        return Err(format!("linha {}: indentação inesperada", l.n));
    }
    Ok(v)
}

struct Parser {
    l: Vec<Linha>,
    i: usize,
}

fn eh_item(t: &str) -> bool {
    t == "-" || t.starts_with("- ")
}

/// Posição do `:` que separa a chave do valor (seguido de espaço ou do fim), fora de aspas
/// e de colchetes.
fn separador(t: &str) -> Option<usize> {
    let b: Vec<(usize, char)> = t.char_indices().collect();
    let mut aspas: Option<char> = None;
    let mut prof = 0i32;
    for (k, &(i, c)) in b.iter().enumerate() {
        match aspas {
            Some(q) => {
                if c == q {
                    aspas = None;
                }
            }
            None => match c {
                '"' | '\'' if k == 0 => aspas = Some(c),
                '[' | '{' if k == 0 || prof > 0 => prof += 1,
                ']' | '}' if prof > 0 => prof -= 1,
                ':' if prof == 0 && b.get(k + 1).is_none_or(|&(_, d)| d == ' ') => return Some(i),
                _ => {}
            },
        }
    }
    None
}

impl Parser {
    fn erro(&self, n: usize, m: &str) -> String {
        format!("linha {n}: {m}")
    }

    fn bloco(&mut self, indent: usize) -> Result<Valor, String> {
        let t = self.l[self.i].texto.clone();
        if eh_item(&t) {
            self.lista(indent)
        } else if separador(&t).is_some() {
            self.mapa(indent)
        } else {
            let n = self.l[self.i].n;
            self.i += 1;
            escalar_ou_fluxo(&t).map_err(|e| self.erro(n, &e))
        }
    }

    fn lista(&mut self, indent: usize) -> Result<Valor, String> {
        let mut itens = Vec::new();
        while let Some(l) = self.l.get(self.i) {
            if l.indent != indent || !eh_item(&l.texto) {
                break;
            }
            let n = l.n;
            let resto = l.texto[1..].trim_start().to_string();
            let desloc = l.texto.len() - resto.len();
            if resto.is_empty() {
                self.i += 1;
                itens.push(self.filho(indent, n)?);
            } else if eh_item(&resto) || separador(&resto).is_some() {
                // O item é um mapa ou lista que começa na mesma linha: vira um bloco mais fundo.
                let l = &mut self.l[self.i];
                l.indent = indent + desloc;
                l.texto = resto;
                let novo = indent + desloc;
                itens.push(self.bloco(novo)?);
            } else {
                self.i += 1;
                itens.push(escalar_ou_fluxo(&resto).map_err(|e| self.erro(n, &e))?);
            }
        }
        Ok(Valor::Lista(itens))
    }

    /// Valor que começa na linha seguinte (indentação maior), ou vazio.
    fn filho(&mut self, indent: usize, n: usize) -> Result<Valor, String> {
        match self.l.get(self.i) {
            Some(l) if l.indent > indent => {
                let ni = l.indent;
                self.bloco(ni)
            }
            // Lista na mesma indentação da chave: `chave:\n- a`.
            Some(l)
                if l.indent == indent
                    && eh_item(&l.texto)
                    && self.l[self.i - 1].texto.ends_with(':') =>
            {
                self.lista(indent)
            }
            _ => {
                let _ = n;
                Ok(Valor::Escalar(String::new()))
            }
        }
    }

    fn mapa(&mut self, indent: usize) -> Result<Valor, String> {
        let mut m: Vec<(String, Valor)> = Vec::new();
        while let Some(l) = self.l.get(self.i) {
            if l.indent < indent {
                break;
            }
            let n = l.n;
            if l.indent > indent {
                return Err(self.erro(n, "indentação inesperada"));
            }
            if eh_item(&l.texto) {
                break;
            }
            let t = l.texto.clone();
            let Some(pos) = separador(&t) else {
                return Err(self.erro(n, "esperava chave: valor"));
            };
            let chave = escalar_ou_fluxo(t[..pos].trim())
                .ok()
                .and_then(|v| v.texto().map(str::to_string))
                .ok_or_else(|| self.erro(n, "chave invalida"))?;
            if m.iter().any(|(k, _)| *k == chave) {
                return Err(self.erro(n, &format!("chave repetida: {chave}")));
            }
            let resto = t[pos + 1..].trim();
            self.i += 1;
            let v = if resto.is_empty() {
                self.filho(indent, n)?
            } else if resto.starts_with(['|', '>']) {
                return Err(self.erro(n, "escalar em bloco (| ou >) nao e suportado"));
            } else {
                escalar_ou_fluxo(resto).map_err(|e| self.erro(n, &e))?
            };
            m.push((chave, v));
        }
        Ok(Valor::Mapa(m))
    }
}

/// Interpreta o texto de um valor numa linha: escalar ou fluxo.
fn escalar_ou_fluxo(t: &str) -> Result<Valor, String> {
    let c: Vec<char> = t.chars().collect();
    let mut p = 0;
    let v = fluxo(&c, &mut p, false)?;
    espacos(&c, &mut p);
    if p != c.len() {
        return Err(format!(
            "texto inesperado: {}",
            c[p..].iter().collect::<String>()
        ));
    }
    Ok(v)
}

fn espacos(c: &[char], p: &mut usize) {
    while *p < c.len() && c[*p] == ' ' {
        *p += 1;
    }
}

fn fluxo(c: &[char], p: &mut usize, dentro: bool) -> Result<Valor, String> {
    espacos(c, p);
    match c.get(*p) {
        Some('[') => {
            *p += 1;
            let mut itens = Vec::new();
            loop {
                espacos(c, p);
                match c.get(*p) {
                    Some(']') => {
                        *p += 1;
                        return Ok(Valor::Lista(itens));
                    }
                    None => return Err("lista sem fechar".to_string()),
                    _ => {}
                }
                itens.push(fluxo(c, p, true)?);
                espacos(c, p);
                match c.get(*p) {
                    Some(',') => *p += 1,
                    Some(']') => {}
                    _ => return Err("esperava , ou ]".to_string()),
                }
            }
        }
        Some('{') => {
            *p += 1;
            let mut m: Vec<(String, Valor)> = Vec::new();
            loop {
                espacos(c, p);
                match c.get(*p) {
                    Some('}') => {
                        *p += 1;
                        return Ok(Valor::Mapa(m));
                    }
                    None => return Err("mapa sem fechar".to_string()),
                    _ => {}
                }
                let k = match fluxo_chave(c, p)? {
                    Valor::Escalar(k) => k,
                    _ => return Err("chave invalida".to_string()),
                };
                espacos(c, p);
                if c.get(*p) != Some(&':') {
                    return Err("esperava : depois da chave".to_string());
                }
                *p += 1;
                let v = fluxo(c, p, true)?;
                if m.iter().any(|(x, _)| *x == k) {
                    return Err(format!("chave repetida: {k}"));
                }
                m.push((k, v));
                espacos(c, p);
                match c.get(*p) {
                    Some(',') => *p += 1,
                    Some('}') => {}
                    _ => return Err("esperava , ou }".to_string()),
                }
            }
        }
        Some('"') => Ok(Valor::Escalar(dupla(c, p)?)),
        Some('\'') => Ok(Valor::Escalar(simples(c, p)?)),
        Some('&' | '*' | '!') => Err("ancoras, aliases e tags nao sao suportados".to_string()),
        _ => Ok(Valor::Escalar(simples_nu(c, p, dentro))),
    }
}

/// Chave dentro de `{}`: escalar até o `:`.
fn fluxo_chave(c: &[char], p: &mut usize) -> Result<Valor, String> {
    espacos(c, p);
    match c.get(*p) {
        Some('"') => Ok(Valor::Escalar(dupla(c, p)?)),
        Some('\'') => Ok(Valor::Escalar(simples(c, p)?)),
        _ => {
            let ini = *p;
            while *p < c.len() && c[*p] != ':' && c[*p] != ',' && c[*p] != '}' {
                *p += 1;
            }
            Ok(Valor::Escalar(
                c[ini..*p].iter().collect::<String>().trim().to_string(),
            ))
        }
    }
}

/// Escalar sem aspas: termina em `,`, `]` ou `}` quando dentro de um fluxo.
fn simples_nu(c: &[char], p: &mut usize, dentro: bool) -> String {
    let ini = *p;
    while *p < c.len() {
        if dentro && matches!(c[*p], ',' | ']' | '}') {
            break;
        }
        *p += 1;
    }
    c[ini..*p].iter().collect::<String>().trim().to_string()
}

fn dupla(c: &[char], p: &mut usize) -> Result<String, String> {
    *p += 1;
    let mut s = String::new();
    while let Some(&ch) = c.get(*p) {
        *p += 1;
        match ch {
            '"' => return Ok(s),
            '\\' => {
                let e = *c.get(*p).ok_or("escape incompleto")?;
                *p += 1;
                s.push(match e {
                    'n' => '\n',
                    't' => '\t',
                    'r' => '\r',
                    '0' => '\0',
                    '"' | '\\' | '/' => e,
                    outra => return Err(format!("escape desconhecido: \\{outra}")),
                });
            }
            ch => s.push(ch),
        }
    }
    Err("aspas sem fechar".to_string())
}

fn simples(c: &[char], p: &mut usize) -> Result<String, String> {
    *p += 1;
    let mut s = String::new();
    while let Some(&ch) = c.get(*p) {
        *p += 1;
        if ch == '\'' {
            if c.get(*p) == Some(&'\'') {
                s.push('\'');
                *p += 1;
            } else {
                return Ok(s);
            }
        } else {
            s.push(ch);
        }
    }
    Err("aspas sem fechar".to_string())
}

#[cfg(test)]
mod testes {
    use super::*;

    fn e(s: &str) -> Valor {
        Valor::Escalar(s.to_string())
    }

    #[test]
    fn mapa_lista_e_fluxo() {
        let v = parse(
            "# topo\nservices:\n  app:\n    image: x:1  # comentario\n    command: [\"a b\", c]\n    \
             environment:\n      A: 1\n      B: 'dois: 2'\n    volumes:\n      - D:\\dados:/dados:ro\n      \
             - type: bind\n        source: /a\n        target: /b\n    cache: {size: 256MB, storage: ram}\n",
        )
        .unwrap();
        let app = &v.mapa().unwrap()[0].1.mapa().unwrap()[0].1;
        let m = app.mapa().unwrap();
        assert_eq!(m[0], ("image".into(), e("x:1")));
        assert_eq!(m[1].1, Valor::Lista(vec![e("a b"), e("c")]));
        assert_eq!(
            m[2].1,
            Valor::Mapa(vec![("A".into(), e("1")), ("B".into(), e("dois: 2"))])
        );
        let vols = m[3].1.lista().unwrap();
        assert_eq!(vols[0], e("D:\\dados:/dados:ro"));
        assert_eq!(
            vols[1],
            Valor::Mapa(vec![
                ("type".into(), e("bind")),
                ("source".into(), e("/a")),
                ("target".into(), e("/b"))
            ])
        );
        assert_eq!(
            m[4].1,
            Valor::Mapa(vec![
                ("size".into(), e("256MB")),
                ("storage".into(), e("ram"))
            ])
        );
    }

    #[test]
    fn lista_na_indentacao_da_chave_e_aninhada() {
        let v = parse("a:\n- 1\n- - x\n  - y\n- k: v\n  w: z\nb: fim\n").unwrap();
        let m = v.mapa().unwrap();
        let l = m[0].1.lista().unwrap();
        assert_eq!(l[0], e("1"));
        assert_eq!(l[1], Valor::Lista(vec![e("x"), e("y")]));
        assert_eq!(l[2].mapa().unwrap().len(), 2);
        assert_eq!(m[1], ("b".into(), e("fim")));
    }

    #[test]
    fn recusa_o_que_nao_suporta() {
        for ruim in [
            "a: |\n  x\n",
            "a: &x 1\n",
            "a: *x\n",
            "a: 1\na: 2\n",
            "a:\n\tb: 1\n",
            "a: [1, 2\n",
            "a: \"aberta\n",
            "a: 1\n---\nb: 2\n",
            "a: 1\n  b: 2\n",
        ] {
            assert!(parse(ruim).is_err(), "{ruim:?}");
        }
    }
}
