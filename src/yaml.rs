//! Compose YAML, read by the `saphyr` crate (full YAML 1.2: anchors, `<<`, block
//! scalars `|` and `>`, flow style, quotes). Here the result becomes a `Value`, with key order
//! preserved. Every scalar arrives as the original text (`1.0`, `0755`, `yes` stay as
//! written); the consumer decides whether it is a number or a boolean. Only one document is accepted.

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

/// Marker keys for the `!reset` and `!override` tags.
pub const RESET: &str = "!reset";
pub const OVERRIDE: &str = "!override";

fn scalar(y: &Yaml) -> Result<String, String> {
    match y {
        Yaml::Representation(t, style, _) => {
            // Unquoted `a:` and `a: ~` are null: empty text, as Compose treats them.
            if matches!(style, ScalarStyle::Plain) && matches!(&**t, "~" | "null" | "Null" | "NULL")
            {
                Ok(String::new())
            } else {
                Ok(t.to_string())
            }
        }
        _ => Err("invalid key or value".to_string()),
    }
}

/// Ordered map. `<<` (the YAML 1.1 merge, used by Compose) is applied last and never
/// overrides a key written in the map itself.
fn map(m: &Mapping) -> Result<Vec<(String, Value)>, String> {
    let mut own: Vec<(String, Value)> = Vec::new();
    let mut merges: Vec<(String, Value)> = Vec::new();
    for (k, v) in m {
        let k = scalar(k).map_err(|_| "key that is not text".to_string())?;
        if k == "<<" {
            let sources: Vec<&Yaml> = match v.as_sequence() {
                Some(l) => l.iter().collect(),
                None => vec![v],
            };
            for f in sources {
                match value(f)? {
                    Value::Map(mm) => merges.extend(mm),
                    _ => return Err("`<<` needs a map".to_string()),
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
        // `!reset` and `!override` (Compose merge): kept as a one-key map for `resolve` to apply.
        Yaml::Tagged(tag, inside) => {
            let name = format!("{}{}", tag.handle, tag.suffix);
            if name.ends_with("reset") {
                Ok(Value::Map(vec![(
                    RESET.to_string(),
                    Value::Scalar(String::new()),
                )]))
            } else if name.ends_with("override") {
                Ok(Value::Map(vec![(OVERRIDE.to_string(), value(inside)?)]))
            } else {
                value(inside)
            }
        }
        Yaml::Sequence(l) => Ok(Value::List(l.iter().map(value).collect::<Result<_, _>>()?)),
        Yaml::Mapping(m) => Ok(Value::Map(map(m)?)),
        Yaml::BadValue => Err("invalid value".to_string()),
        _ => Ok(Value::Scalar(scalar(y)?)),
    }
}

/// Reads a YAML document.
pub fn parse(text: &str) -> Result<Value, String> {
    let mut loader = YamlLoader::<Yaml>::default();
    // Without interpreting the scalars: the written text is what arrives.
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
        _ => Err("only one document is supported".to_string()),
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
            "# top\nservices:\n  app:\n    image: x:1  # comment\n    command: [\"a b\", c]\n    \
             environment:\n      A: 1\n      B: 'two: 2'\n    volumes:\n      - D:\\data:/data:ro\n      \
             - type: bind\n        source: /a\n        target: /b\n    cache: {size: 256MB, storage: ram}\n",
        )
        .unwrap();
        let app = &v.map().unwrap()[0].1.map().unwrap()[0].1;
        let m = app.map().unwrap();
        assert_eq!(m[0], ("image".into(), e("x:1")));
        assert_eq!(m[1].1, Value::List(vec![e("a b"), e("c")]));
        assert_eq!(
            m[2].1,
            Value::Map(vec![("A".into(), e("1")), ("B".into(), e("two: 2"))])
        );
        let vols = m[3].1.list().unwrap();
        assert_eq!(vols[0], e("D:\\data:/data:ro"));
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
        let v = parse("a:\n- 1\n- - x\n  - y\n- k: v\n  w: z\nb: end\n").unwrap();
        let m = v.map().unwrap();
        let l = m[0].1.list().unwrap();
        assert_eq!(l[0], e("1"));
        assert_eq!(l[1], Value::List(vec![e("x"), e("y")]));
        assert_eq!(l[2].map().unwrap().len(), 2);
        assert_eq!(m[1], ("b".into(), e("end")));
    }

    #[test]
    fn rejects_what_it_does_not_support() {
        for bad in [
            "a: *x\n",
            "a: 1\na: 2\n",
            "a:\n\tb: 1\n",
            "a: [1, 2\n",
            "a: \"open\n",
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
            "    note: >\n",
            "      one\n",
            "      two\n",
            "    zero: 0755\n",
            "    empty:\n",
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
            get("note"),
            Some(e("one two
"))
        );
        assert_eq!(get("zero"), Some(e("0755")));
        assert_eq!(get("empty"), Some(e("")));
    }
}
