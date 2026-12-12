//! YAML do Compose, lido pela crate `saphyr` (YAML 1.2 completo: âncoras, `<<`, escalares em
//! bloco `|` e `>`, fluxo, aspas). Aqui o resultado vira `Valor`, com a ordem das chaves
//! preservada. Todo escalar chega como o texto original (`1.0`, `0755`, `yes` ficam como
//! escritos); quem consome decide se é número ou booleano. Só um documento é aceito.

use saphyr::{Mapping, ScalarStyle, Yaml, YamlLoader};
use saphyr_parser::Parser;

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

fn escalar(y: &Yaml) -> Result<String, String> {
    match y {
        Yaml::Representation(t, estilo, _) => {
            // `a:` e `a: ~` sem aspas são nulos: texto vazio, como o Compose trata.
            if matches!(estilo, ScalarStyle::Plain)
                && matches!(&**t, "~" | "null" | "Null" | "NULL")
            {
                Ok(String::new())
            } else {
                Ok(t.to_string())
            }
        }
        _ => Err("chave ou valor invalido".to_string()),
    }
}

/// Mapa em ordem. `<<` (mescla do YAML 1.1, usada pelo Compose) entra por último e nunca
/// sobrescreve uma chave escrita no próprio mapa.
fn mapa(m: &Mapping) -> Result<Vec<(String, Valor)>, String> {
    let mut proprios: Vec<(String, Valor)> = Vec::new();
    let mut mesclas: Vec<(String, Valor)> = Vec::new();
    for (k, v) in m {
        let k = escalar(k).map_err(|_| "chave que nao e texto".to_string())?;
        if k == "<<" {
            let fontes: Vec<&Yaml> = match v.as_sequence() {
                Some(l) => l.iter().collect(),
                None => vec![v],
            };
            for f in fontes {
                match valor(f)? {
                    Valor::Mapa(mm) => mesclas.extend(mm),
                    _ => return Err("`<<` precisa de um mapa".to_string()),
                }
            }
        } else {
            proprios.push((k, valor(v)?));
        }
    }
    for (k, v) in mesclas {
        if !proprios.iter().any(|(p, _)| *p == k) {
            proprios.push((k, v));
        }
    }
    Ok(proprios)
}

fn valor(y: &Yaml) -> Result<Valor, String> {
    match y {
        Yaml::Tagged(_, dentro) => valor(dentro),
        Yaml::Sequence(l) => Ok(Valor::Lista(l.iter().map(valor).collect::<Result<_, _>>()?)),
        Yaml::Mapping(m) => Ok(Valor::Mapa(mapa(m)?)),
        Yaml::BadValue => Err("valor invalido".to_string()),
        _ => Ok(Valor::Escalar(escalar(y)?)),
    }
}

/// Lê um documento YAML.
pub fn parse(texto: &str) -> Result<Valor, String> {
    let mut carregador = YamlLoader::<Yaml>::default();
    // Sem interpretar os escalares: o texto escrito é o que chega.
    carregador.early_parse(false);
    Parser::new_from_str(texto)
        .load(&mut carregador, true)
        .map_err(|e| e.to_string())?;
    if let Some(e) = carregador.error() {
        return Err(e.to_string());
    }
    let mut docs = carregador.into_documents();
    match docs.len() {
        0 => Ok(Valor::Mapa(Vec::new())),
        1 => valor(&docs.remove(0)),
        _ => Err("so um documento e suportado".to_string()),
    }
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

    #[test]
    fn ancoras_mescla_e_blocos() {
        let v = parse(concat!(
            "x-base: &base\n",
            "  image: a:1\n",
            "  user: \"0\"\n",
            "services:\n",
            "  app:\n",
            "    <<: *base\n",
            "    user: \"7\"\n",
            "    command: |\n",
            "      sh -c\n",
            "      ls\n",
            "    nota: >\n",
            "      um\n",
            "      dois\n",
            "    zero: 0755\n",
            "    vazio:\n",
        ))
        .unwrap();
        let app = v.mapa().unwrap()[1].1.mapa().unwrap()[0]
            .1
            .mapa()
            .unwrap()
            .to_vec();
        let pega = |k: &str| app.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        assert_eq!(pega("image"), Some(e("a:1")));
        assert_eq!(pega("user"), Some(e("7")));
        assert_eq!(
            pega("command"),
            Some(e("sh -c
ls
"))
        );
        assert_eq!(
            pega("nota"),
            Some(e("um dois
"))
        );
        assert_eq!(pega("zero"), Some(e("0755")));
        assert_eq!(pega("vazio"), Some(e("")));
    }
}
