//! The subset of Go's `text/template` that `docker ... --format` users write: field paths,
//! pipelines, `json`, `index`, `join`, `len`, `lower`/`upper`/`title`, `split`, `eq`/`ne`/`not`/`and`/`or`,
//! `if`/`else`/`end`, `range`, `with`, and the `table` prefix.

use serde_json::Value;

#[derive(Debug, Clone, PartialEq)]
enum Node {
    Text(String),
    Action(String),
    Range(String, Vec<Node>, Vec<Node>),
    If(String, Vec<Node>, Vec<Node>),
    With(String, Vec<Node>, Vec<Node>),
}

fn parse(src: &str) -> Result<Vec<Node>, String> {
    // Pieces: text and `{{ ... }}` actions.
    let mut pieces: Vec<(bool, String)> = Vec::new();
    let mut rest = src;
    while let Some(i) = rest.find("{{") {
        if i > 0 {
            pieces.push((false, rest[..i].to_string()));
        }
        let j = rest[i..].find("}}").ok_or("template: unclosed action")?;
        let inner = rest[i + 2..i + j].trim();
        // `{{-` and `-}}` trim neighbouring spaces.
        pieces.push((true, inner.to_string()));
        rest = &rest[i + j + 2..];
    }
    if !rest.is_empty() {
        pieces.push((false, rest.to_string()));
    }
    let mut pos = 0;
    let nodes = block(&pieces, &mut pos, false)?;
    if pos < pieces.len() {
        return Err("template: unexpected {{end}}".into());
    }
    Ok(nodes)
}

fn block(p: &[(bool, String)], pos: &mut usize, nested: bool) -> Result<Vec<Node>, String> {
    let mut out = Vec::new();
    while *pos < p.len() {
        let (is_action, text) = &p[*pos];
        if !*is_action {
            out.push(Node::Text(text.clone()));
            *pos += 1;
            continue;
        }
        let word = text.split_whitespace().next().unwrap_or("");
        match word {
            "end" | "else" => {
                if nested {
                    return Ok(out);
                }
                return Err(format!("template: unexpected {{{{{word}}}}}"));
            }
            "range" | "if" | "with" => {
                let cond = text[word.len()..].trim().to_string();
                *pos += 1;
                let body = block(p, pos, true)?;
                let mut other = Vec::new();
                if p.get(*pos)
                    .is_some_and(|(a, t)| *a && t.starts_with("else"))
                {
                    *pos += 1;
                    other = block(p, pos, true)?;
                }
                if !p.get(*pos).is_some_and(|(a, t)| *a && t == "end") {
                    return Err("template: missing {{end}}".into());
                }
                *pos += 1;
                out.push(match word {
                    "range" => Node::Range(cond, body, other),
                    "if" => Node::If(cond, body, other),
                    _ => Node::With(cond, body, other),
                });
            }
            _ => {
                out.push(Node::Action(text.clone()));
                *pos += 1;
            }
        }
    }
    if nested {
        return Err("template: missing {{end}}".into());
    }
    Ok(out)
}

/// Words of an action: quoted strings stay whole; `|` and parentheses are their own words.
fn words(s: &str) -> Vec<String> {
    let mut v = Vec::new();
    let mut cur = String::new();
    let mut q: Option<char> = None;
    for c in s.chars() {
        match (q, c) {
            (Some(x), c) if c == x => {
                cur.push(c);
                v.push(std::mem::take(&mut cur));
                q = None;
            }
            (Some(_), c) => cur.push(c),
            (None, '"' | '`') => {
                if !cur.is_empty() {
                    v.push(std::mem::take(&mut cur));
                }
                cur.push(c);
                q = Some(c);
            }
            (None, '|' | '(' | ')') => {
                if !cur.is_empty() {
                    v.push(std::mem::take(&mut cur));
                }
                v.push(c.to_string());
            }
            (None, c) if c.is_whitespace() => {
                if !cur.is_empty() {
                    v.push(std::mem::take(&mut cur));
                }
            }
            (None, c) => cur.push(c),
        }
    }
    if !cur.is_empty() {
        v.push(cur);
    }
    v
}

fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// Go's default formatting (`fmt.Sprint`) of a value.
pub fn show(v: &Value) -> String {
    match v {
        Value::Null => "<nil>".to_string(),
        Value::String(s) => s.clone(),
        Value::Array(a) => format!("[{}]", a.iter().map(show).collect::<Vec<_>>().join(" ")),
        Value::Object(o) => format!(
            "map[{}]",
            o.iter()
                .map(|(k, x)| format!("{k}:{}", show(x)))
                .collect::<Vec<_>>()
                .join(" ")
        ),
        x => x.to_string(),
    }
}

fn path(dot: &Value, p: &str) -> Value {
    let mut cur = dot.clone();
    for part in p
        .trim_start_matches('.')
        .split('.')
        .filter(|x| !x.is_empty())
    {
        cur = match &cur {
            Value::Object(o) => match o.get(part) {
                Some(v) => v.clone(),
                None => return Value::String("<no value>".into()),
            },
            _ => return Value::String("<no value>".into()),
        };
    }
    cur
}

fn operand(w: &str, dot: &Value) -> Value {
    if w == "." || w.starts_with('.') {
        path(dot, w)
    } else if (w.starts_with('"') && w.ends_with('"') && w.len() >= 2)
        || (w.starts_with('`') && w.ends_with('`') && w.len() >= 2)
    {
        let inner = &w[1..w.len() - 1];
        Value::String(
            inner
                .replace("\\n", "\n")
                .replace("\\t", "\t")
                .replace("\\\"", "\""),
        )
    } else if let Ok(n) = w.parse::<i64>() {
        Value::from(n)
    } else if w == "true" || w == "false" {
        Value::Bool(w == "true")
    } else {
        Value::String(w.to_string())
    }
}

fn call(f: &str, a: &[Value]) -> Result<Value, String> {
    let s = |i: usize| a.get(i).map(show).unwrap_or_default();
    Ok(match f {
        "json" => Value::String(a.first().map(Value::to_string).unwrap_or_default()),
        "upper" => Value::String(s(0).to_uppercase()),
        "lower" => Value::String(s(0).to_lowercase()),
        "title" => Value::String(
            s(0).split(' ')
                .map(|w| {
                    let mut c = w.chars();
                    c.next().map_or_else(String::new, |f| {
                        f.to_uppercase().collect::<String>() + c.as_str()
                    })
                })
                .collect::<Vec<_>>()
                .join(" "),
        ),
        "join" => Value::String(
            a.first()
                .and_then(Value::as_array)
                .map(|l| l.iter().map(show).collect::<Vec<_>>().join(&s(1)))
                .unwrap_or_default(),
        ),
        "split" => Value::Array(
            s(0).split(&s(1))
                .map(|x| Value::String(x.to_string()))
                .collect(),
        ),
        "len" => Value::from(match a.first() {
            Some(Value::Array(l)) => l.len(),
            Some(Value::Object(o)) => o.len(),
            Some(Value::String(t)) => t.chars().count(),
            _ => 0,
        }),
        "index" => {
            let mut cur = a.first().cloned().unwrap_or(Value::Null);
            for k in &a[1.min(a.len())..] {
                cur = match (&cur, k) {
                    (Value::Object(o), k) => o.get(&show(k)).cloned().unwrap_or(Value::Null),
                    (Value::Array(l), Value::Number(n)) => n
                        .as_u64()
                        .and_then(|i| l.get(i as usize))
                        .cloned()
                        .unwrap_or(Value::Null),
                    _ => Value::Null,
                };
            }
            cur
        }
        "eq" => Value::Bool(a.iter().skip(1).any(|x| show(x) == s(0))),
        "ne" => Value::Bool(
            show(a.first().unwrap_or(&Value::Null)) != show(a.get(1).unwrap_or(&Value::Null)),
        ),
        "not" => Value::Bool(!a.first().is_some_and(truthy)),
        "and" => Value::Bool(a.iter().all(truthy)),
        "or" => Value::Bool(a.iter().any(truthy)),
        "println" => Value::String(format!(
            "{}\n",
            a.iter().map(show).collect::<Vec<_>>().join(" ")
        )),
        "print" => Value::String(a.iter().map(show).collect::<Vec<_>>().join(" ")),
        "truncate" => Value::String(
            s(0).chars()
                .take(a.get(1).and_then(Value::as_u64).unwrap_or(0) as usize)
                .collect(),
        ),
        "pad" => {
            let n = a.get(1).and_then(Value::as_u64).unwrap_or(0) as usize;
            Value::String(format!("{:<n$}", s(0)))
        }
        _ => return Err(format!("template: function {f:?} not defined")),
    })
}

const FUNCS: [&str; 17] = [
    "json", "upper", "lower", "title", "join", "split", "len", "index", "eq", "ne", "not", "and",
    "or", "println", "print", "truncate", "pad",
];

/// Value of one pipeline (`a | f x | g`).
fn pipeline(expr: &str, dot: &Value) -> Result<Value, String> {
    let w = words(expr);
    let mut stages: Vec<Vec<String>> = vec![Vec::new()];
    let mut depth = 0;
    for x in w {
        match x.as_str() {
            "(" => {
                depth += 1;
                stages.last_mut().expect("stage").push(x);
            }
            ")" => {
                depth -= 1;
                stages.last_mut().expect("stage").push(x);
            }
            "|" if depth == 0 => stages.push(Vec::new()),
            _ => stages.last_mut().expect("stage").push(x),
        }
    }
    let mut prev: Option<Value> = None;
    for st in stages {
        prev = Some(command(&st, dot, prev.take())?);
    }
    Ok(prev.unwrap_or(Value::Null))
}

fn command(w: &[String], dot: &Value, piped: Option<Value>) -> Result<Value, String> {
    let Some(first) = w.first() else {
        return Ok(Value::Null);
    };
    let args = |from: usize| -> Result<Vec<Value>, String> {
        let mut out = Vec::new();
        let mut i = from;
        while i < w.len() {
            if w[i] == "(" {
                let mut depth = 1;
                let mut j = i + 1;
                while j < w.len() && depth > 0 {
                    match w[j].as_str() {
                        "(" => depth += 1,
                        ")" => depth -= 1,
                        _ => {}
                    }
                    j += 1;
                }
                out.push(pipeline(&w[i + 1..j - 1].join(" "), dot)?);
                i = j;
            } else {
                out.push(operand(&w[i], dot));
                i += 1;
            }
        }
        Ok(out)
    };
    if FUNCS.contains(&first.as_str()) {
        let mut a = args(1)?;
        if let Some(p) = piped {
            a.push(p);
        }
        call(first, &a)
    } else if first == "(" {
        let a = args(0)?;
        Ok(a.into_iter().next().unwrap_or(Value::Null))
    } else {
        Ok(operand(first, dot))
    }
}

fn run(nodes: &[Node], dot: &Value, out: &mut String) -> Result<(), String> {
    for n in nodes {
        match n {
            Node::Text(t) => out.push_str(t),
            Node::Action(e) => out.push_str(&show(&pipeline(e, dot)?)),
            Node::If(c, a, b) => run(if truthy(&pipeline(c, dot)?) { a } else { b }, dot, out)?,
            Node::With(c, a, b) => {
                let v = pipeline(c, dot)?;
                if truthy(&v) {
                    run(a, &v, out)?;
                } else {
                    run(b, dot, out)?;
                }
            }
            Node::Range(c, a, b) => {
                let v = pipeline(c, dot)?;
                let items: Vec<Value> = match &v {
                    Value::Array(l) => l.clone(),
                    Value::Object(o) => o.values().cloned().collect(),
                    _ => Vec::new(),
                };
                if items.is_empty() {
                    run(b, dot, out)?;
                }
                for it in &items {
                    run(a, it, out)?;
                }
            }
        }
    }
    Ok(())
}

/// Renders `format` over `value`.
pub fn render(format: &str, value: &Value) -> Result<String, String> {
    let nodes = parse(format)?;
    let mut out = String::new();
    run(&nodes, value, &mut out)?;
    Ok(out)
}

/// `--format` over rows: `table ...` adds a header (named by `headers`: field → title); `json` prints
/// each row as JSON. Returns the text to print.
pub fn rows(format: &str, rows: &[Value], headers: &[(&str, &str)]) -> Result<String, String> {
    let (table, f) = match format.strip_prefix("table") {
        Some(r) => (true, r.trim_start()),
        None => (false, format),
    };
    let f = if f.is_empty() && table {
        headers
            .iter()
            .map(|(k, _)| format!("{{{{.{k}}}}}"))
            .collect::<Vec<_>>()
            .join("\t")
    } else {
        f.to_string()
    };
    let f = f.replace("\\t", "\t").replace("\\n", "\n");
    let mut lines: Vec<String> = Vec::new();
    if table {
        let names: Vec<String> = parse(&f)?
            .iter()
            .filter_map(|n| match n {
                Node::Action(a) => {
                    let key = a
                        .trim_start_matches('.')
                        .split(['.', ' '])
                        .next()
                        .unwrap_or("")
                        .to_string();
                    Some(
                        headers
                            .iter()
                            .find(|(k, _)| *k == key)
                            .map_or_else(|| key.to_uppercase(), |(_, h)| (*h).to_string()),
                    )
                }
                _ => None,
            })
            .collect();
        lines.push(names.join("\t"));
    }
    for r in rows {
        lines.push(render(&f, r)?);
    }
    if table {
        // Columns aligned on the tabs, like Go's tabwriter (two spaces of padding).
        let cells: Vec<Vec<&str>> = lines.iter().map(|l| l.split('\t').collect()).collect();
        let cols = cells.iter().map(Vec::len).max().unwrap_or(0);
        let mut width = vec![0usize; cols];
        for r in &cells {
            for (i, c) in r.iter().enumerate() {
                width[i] = width[i].max(c.chars().count());
            }
        }
        return Ok(cells
            .iter()
            .map(|r| {
                r.iter()
                    .enumerate()
                    .map(|(i, c)| {
                        if i + 1 == r.len() {
                            (*c).to_string()
                        } else {
                            format!("{c:<w$}", w = width[i] + 3)
                        }
                    })
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
            + "\n");
    }
    Ok(lines.join("\n") + if lines.is_empty() { "" } else { "\n" })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn paths_pipelines_and_blocks() {
        let v = json!({"A": {"B": 5}, "L": ["x", "y"], "M": {"k": "v"}, "S": "hi", "E": []});
        assert_eq!(render("{{.A.B}}", &v).unwrap(), "5");
        assert_eq!(render("{{json .L}}", &v).unwrap(), "[\"x\",\"y\"]");
        assert_eq!(render("{{join .L \",\"}}", &v).unwrap(), "x,y");
        assert_eq!(render("{{index .M \"k\"}}", &v).unwrap(), "v");
        assert_eq!(render("{{.S | upper}}", &v).unwrap(), "HI");
        assert_eq!(render("{{range .L}}<{{.}}>{{end}}", &v).unwrap(), "<x><y>");
        assert_eq!(render("{{if .E}}a{{else}}b{{end}}", &v).unwrap(), "b");
        assert_eq!(render("{{with .A}}{{.B}}{{end}}", &v).unwrap(), "5");
        assert_eq!(render("{{len .L}}", &v).unwrap(), "2");
        assert_eq!(render("{{.Nope}}", &v).unwrap(), "<no value>");
        assert!(render("{{nofn 1}}", &v).is_ok());
        assert!(render("{{if .S}}", &v).is_err());
    }

    #[test]
    fn tables_align() {
        let r = vec![
            json!({"ID": "a1", "Names": "web"}),
            json!({"ID": "b22", "Names": "db"}),
        ];
        let t = rows(
            "table {{.ID}}\t{{.Names}}",
            &r,
            &[("ID", "CONTAINER ID"), ("Names", "NAMES")],
        )
        .unwrap();
        let lines: Vec<&str> = t.lines().collect();
        assert_eq!(lines[0], "CONTAINER ID   NAMES");
        assert_eq!(lines[1], "a1             web");
    }
}
