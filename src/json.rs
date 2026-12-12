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
    pub fn numero(&self) -> Option<f64> {
        match self {
            J::Num(n) => n.parse().ok(),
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
    serde_json::to_string(s).expect("texto sempre vira JSON")
}

/// Lista de textos em JSON.
pub fn lista_de_textos(v: &[String]) -> String {
    serde_json::to_string(v).expect("texto sempre vira JSON")
}

fn de(v: serde_json::Value) -> J {
    use serde_json::Value as V;
    match v {
        V::Null => J::Nulo,
        V::Bool(b) => J::Bool(b),
        V::Number(n) => J::Num(n.to_string()),
        V::String(t) => J::Texto(t),
        V::Array(l) => J::Lista(l.into_iter().map(de).collect()),
        V::Object(m) => J::Obj(m.into_iter().map(|(k, v)| (k, de(v))).collect()),
    }
}

pub fn parse(texto: &str) -> Result<J, String> {
    serde_json::from_str(texto)
        .map(de)
        .map_err(|e| format!("json: {e}"))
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
