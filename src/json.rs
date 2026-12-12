//! Minimal JSON: enough to read and write the manifest and the configuration of an OCI image.

#[derive(Debug, Clone, PartialEq)]
pub enum J {
    Null,
    Bool(bool),
    /// Number, as it came in the text.
    Num(String),
    Text(String),
    List(Vec<J>),
    Obj(Vec<(String, J)>),
}

impl J {
    pub fn get(&self, key: &str) -> Option<&J> {
        match self {
            J::Obj(m) => m.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
    pub fn text(&self) -> Option<&str> {
        match self {
            J::Text(s) => Some(s),
            _ => None,
        }
    }
    pub fn number(&self) -> Option<f64> {
        match self {
            J::Num(n) => n.parse().ok(),
            _ => None,
        }
    }
    /// The list; `null` counts as an empty list (Docker writes `"Cmd": null`).
    pub fn list(&self) -> &[J] {
        match self {
            J::List(l) => l,
            _ => &[],
        }
    }
    /// `get(key)` as a list of strings.
    pub fn texts(&self, key: &str) -> Vec<String> {
        self.get(key)
            .map(|v| {
                v.list()
                    .iter()
                    .filter_map(|x| x.text().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// Quoted, escaped string.
pub fn quotes(s: &str) -> String {
    serde_json::to_string(s).expect("a string always becomes JSON")
}

/// List of strings as JSON.
pub fn texts_list(v: &[String]) -> String {
    serde_json::to_string(v).expect("a string always becomes JSON")
}

fn from(v: serde_json::Value) -> J {
    use serde_json::Value as V;
    match v {
        V::Null => J::Null,
        V::Bool(b) => J::Bool(b),
        V::Number(n) => J::Num(n.to_string()),
        V::String(t) => J::Text(t),
        V::Array(l) => J::List(l.into_iter().map(from).collect()),
        V::Object(m) => J::Obj(m.into_iter().map(|(k, v)| (k, from(v))).collect()),
    }
}

pub fn parse(text: &str) -> Result<J, String> {
    serde_json::from_str(text)
        .map(from)
        .map_err(|e| format!("json: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_and_writes() {
        let j = parse(r#"{"a":[1,"x\né😀",null,true],"b":{"c":"d"},"n":null}"#).unwrap();
        assert_eq!(j.get("a").unwrap().list().len(), 4);
        assert_eq!(j.get("a").unwrap().list()[1].text(), Some("x\né😀"));
        assert_eq!(j.get("b").unwrap().get("c").unwrap().text(), Some("d"));
        assert!(j.get("n").unwrap().list().is_empty());
        assert_eq!(
            parse(&quotes("a\"b\\c\n\u{1}")).unwrap(),
            J::Text("a\"b\\c\n\u{1}".to_string())
        );
        for bad in ["{", "[1,]x", "{\"a\" 1}", "\"abc", "nul"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }
}
