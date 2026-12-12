//! YAML do Compose, lido pela crate `saphyr` (YAML 1.2 completo: âncoras, `<<`, escalares em
//! bloco `|` e `>`, fluxo, aspas). Aqui o resultado vira `Value`, com a ordem das chaves
//! preservada. Todo escalar chega como o texto original (`1.0`, `0755`, `yes` ficam como
//! escritos); quem consome decide se é número ou booleano. Só um documento é aceito.

use saphyr::{Mapping, ScalarStyle, Yaml, YamlLoader};
use saphyr_parser::Parser;

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Scalar(String),
    List(Vec<Value>),
    Map(Vec<(String, Value)>),
}

impl Value {
    pub fn text(&self) -> Option<&str> {
        match self {
            Value::Scalar(s) => Some(s),
            _ => None,
        }
    }
    pub fn list(&self) -> Option<&[Value]> {
        match self {
            Value::List(l) => Some(l),
            _ => None,
        }
    }
    pub fn map(&self) -> Option<&[(String, Value)]> {
        match self {
            Value::Map(m) => Some(m),
            _ => None,
        }
    }
}

fn scalar(y: &Yaml) -> Result<String, String> {
    match y {
        Yaml::Representation(t, style, _) => {
            // `a:` e `a: ~` sem aspas são nulos: texto vazio, como o Compose trata.
            if matches!(style, ScalarStyle::Plain) && matches!(&**t, "~" | "null" | "Null" | "NULL")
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
fn map(m: &Mapping) -> Result<Vec<(String, Value)>, String> {
    let mut own: Vec<(String, Value)> = Vec::new();
    let mut merges: Vec<(String, Value)> = Vec::new();
    for (k, v) in m {
        let k = scalar(k).map_err(|_| "chave que nao e texto".to_string())?;
        if k == "<<" {
            let sources: Vec<&Yaml> = match v.as_sequence() {
                Some(l) => l.iter().collect(),
                None => vec![v],
            };
            for f in sources {
                match value(f)? {
                    Value::Map(mm) => merges.extend(mm),
                    _ => return Err("`<<` precisa de um mapa".to_string()),
                }
            }
        } else {
            own.push((k, value(v)?));
        }
    }
    for (k, v) in merges {
        if !own.iter().any(|(p, _)| *p == k) {
            own.push((k, v));
        }
    }
    Ok(own)
}

fn value(y: &Yaml) -> Result<Value, String> {
    match y {
        Yaml::Tagged(_, inside) => value(inside),
        Yaml::Sequence(l) => Ok(Value::List(l.iter().map(value).collect::<Result<_, _>>()?)),
        Yaml::Mapping(m) => Ok(Value::Map(map(m)?)),
        Yaml::BadValue => Err("valor invalido".to_string()),
        _ => Ok(Value::Scalar(scalar(y)?)),
    }
}

/// Lê um documento YAML.
pub fn parse(text: &str) -> Result<Value, String> {
    let mut loader = YamlLoader::<Yaml>::default();
    // Sem interpretar os escalares: o texto escrito é o que chega.
    loader.early_parse(false);
    Parser::new_from_str(text)
        .load(&mut loader, true)
        .map_err(|e| e.to_string())?;
    if let Some(e) = loader.error() {
        return Err(e.to_string());
    }
    let mut docs = loader.into_documents();
    match docs.len() {
        0 => Ok(Value::Map(Vec::new())),
        1 => value(&docs.remove(0)),
        _ => Err("so um documento e suportado".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(s: &str) -> Value {
        Value::Scalar(s.to_string())
    }

    #[test]
    fn map_list_and_stream() {
        let v = parse(
            "# topo\nservices:\n  app:\n    image: x:1  # comentario\n    command: [\"a b\", c]\n    \
             environment:\n      A: 1\n      B: 'dois: 2'\n    volumes:\n      - D:\\dados:/dados:ro\n      \
             - type: bind\n        source: /a\n        target: /b\n    cache: {size: 256MB, storage: ram}\n",
        )
        .unwrap();
        let app = &v.map().unwrap()[0].1.map().unwrap()[0].1;
        let m = app.map().unwrap();
        assert_eq!(m[0], ("image".into(), e("x:1")));
        assert_eq!(m[1].1, Value::List(vec![e("a b"), e("c")]));
        assert_eq!(
            m[2].1,
            Value::Map(vec![("A".into(), e("1")), ("B".into(), e("dois: 2"))])
        );
        let vols = m[3].1.list().unwrap();
        assert_eq!(vols[0], e("D:\\dados:/dados:ro"));
        assert_eq!(
            vols[1],
            Value::Map(vec![
                ("type".into(), e("bind")),
                ("source".into(), e("/a")),
                ("target".into(), e("/b"))
            ])
        );
        assert_eq!(
            m[4].1,
            Value::Map(vec![
                ("size".into(), e("256MB")),
                ("storage".into(), e("ram"))
            ])
        );
    }

    #[test]
    fn list_at_key_indentation_is_nested() {
        let v = parse("a:\n- 1\n- - x\n  - y\n- k: v\n  w: z\nb: fim\n").unwrap();
        let m = v.map().unwrap();
        let l = m[0].1.list().unwrap();
        assert_eq!(l[0], e("1"));
        assert_eq!(l[1], Value::List(vec![e("x"), e("y")]));
        assert_eq!(l[2].map().unwrap().len(), 2);
        assert_eq!(m[1], ("b".into(), e("fim")));
    }

    #[test]
    fn rejects_what_it_does_not_support() {
        for bad in [
            "a: *x\n",
            "a: 1\na: 2\n",
            "a:\n\tb: 1\n",
            "a: [1, 2\n",
            "a: \"aberta\n",
            "a: 1\n---\nb: 2\n",
            "a: 1\n  b: 2\n",
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn anchors_merge_and_blocks() {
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
        let app = v.map().unwrap()[1].1.map().unwrap()[0]
            .1
            .map()
            .unwrap()
            .to_vec();
        let get = |k: &str| app.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        assert_eq!(get("image"), Some(e("a:1")));
        assert_eq!(get("user"), Some(e("7")));
        assert_eq!(
            get("command"),
            Some(e("sh -c
ls
"))
        );
        assert_eq!(
            get("nota"),
            Some(e("um dois
"))
        );
        assert_eq!(get("zero"), Some(e("0755")));
        assert_eq!(get("vazio"), Some(e("")));
    }
}
