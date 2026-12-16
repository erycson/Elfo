//! The file patterns of `COPY --exclude` and `--parents`, matched as BuildKit does
//! (`moby/patternmatcher`): the build and the keys of its cache must agree with it.

/// What each pattern said of a folder, for the entries below it.
pub type Matched = Vec<bool>;

pub struct Patterns(Vec<(bool, Vec<char>)>);

impl Patterns {
    pub fn new(patterns: &[String]) -> Patterns {
        Patterns(
            patterns
                .iter()
                .map(|p| p.trim())
                .filter(|p| !p.is_empty())
                .map(|p| {
                    let (negated, p) = match p.strip_prefix('!') {
                        Some(rest) => (true, rest),
                        None => (false, p),
                    };
                    let absolute = p.starts_with('/');
                    let clean = crate::dockerfile::normalize(&format!("/{p}"));
                    let clean = if absolute { &clean } else { &clean[1..] };
                    (negated, clean.chars().collect())
                })
                .collect(),
        )
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Whether `path` matches, given what its folder matched; without that, the folders above
    /// the path are tried too.
    pub fn matches(&self, path: &str, above: Option<&Matched>) -> (bool, Matched) {
        let mut matched = false;
        let mut each = vec![false; self.0.len()];
        for (i, (negated, pattern)) in self.0.iter().enumerate() {
            let mut hit = above.is_some_and(|a| a[i]);
            if !hit {
                // Only a pattern that could change the answer is tried.
                if *negated != matched {
                    continue;
                }
                hit = one(pattern, path)
                    || above.is_none()
                        && path
                            .match_indices('/')
                            .any(|(end, _)| one(pattern, &path[..end]));
            }
            each[i] = hit;
            if hit {
                matched = !negated;
            }
        }
        (matched, each)
    }
}

fn one(pattern: &[char], path: &str) -> bool {
    let path: Vec<char> = path.chars().collect();
    // `**text` with nothing else special is a plain suffix.
    if let ['*', '*', rest @ ..] = pattern
        && !rest
            .iter()
            .any(|c| matches!(c, '*' | '?' | '[' | ']' | '\\'))
    {
        return path.ends_with(rest) || rest.first() == Some(&'/') && path == rest[1..];
    }
    glob(pattern, &path)
}

/// `*` and `?` stay within a name; `**/` is any number of folders and a final `**` anything.
fn glob(pattern: &[char], s: &[char]) -> bool {
    match pattern {
        [] => s.is_empty(),
        ['*', '*'] | ['*', '*', '/'] => true,
        ['*', '*', rest @ ..] => {
            let rest = rest.strip_prefix(&['/']).unwrap_or(rest);
            glob(rest, s) || (0..s.len()).any(|i| s[i] == '/' && glob(rest, &s[i + 1..]))
        }
        ['*', rest @ ..] => (0..=s.len())
            .take_while(|&i| i == 0 || s[i - 1] != '/')
            .any(|i| glob(rest, &s[i..])),
        ['?', rest @ ..] => s.first().is_some_and(|&c| c != '/') && glob(rest, &s[1..]),
        ['[', rest @ ..] => {
            let Some(end) = rest.iter().skip(1).position(|&c| c == ']').map(|i| i + 1) else {
                return false;
            };
            s.first()
                .is_some_and(|&c| class(&rest[..end], c) && glob(&rest[end + 1..], &s[1..]))
        }
        ['\\', c, rest @ ..] => s.first() == Some(c) && glob(rest, &s[1..]),
        [c, rest @ ..] => s.first() == Some(c) && glob(rest, &s[1..]),
    }
}

/// `[abc]`, `[a-z]` and `[^...]`.
fn class(mut set: &[char], c: char) -> bool {
    let negated = set.first() == Some(&'^');
    if negated {
        set = &set[1..];
    }
    let mut found = false;
    while let Some((&first, rest)) = set.split_first() {
        if let ['-', last, more @ ..] = rest {
            found |= (first..=*last).contains(&c);
            set = more;
        } else {
            found |= first == c;
            set = rest;
        }
    }
    found != negated
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matches(patterns: &[&str], path: &str) -> bool {
        let patterns: Vec<String> = patterns.iter().map(ToString::to_string).collect();
        Patterns::new(&patterns).matches(path, None).0
    }

    #[test]
    fn patterns_match_as_in_buildkit() {
        assert!(matches(&["*.md"], "a.md"));
        assert!(!matches(&["*.md"], "d/a.md"));
        assert!(matches(&["**/*.md"], "d/e/a.md"));
        assert!(matches(&["**/*.md"], "a.md"));
        assert!(matches(&["d"], "d/e/a"));
        assert!(matches(&["d/**"], "d/e"));
        assert!(!matches(&["d/**"], "d"));
        assert!(matches(&["**/tmp"], "a/tmp"));
        assert!(matches(&["**tmp"], "atmp"));
        assert!(matches(&["a/**/b"], "a/b"));
        assert!(matches(&["f[0-9]"], "f1"));
        assert!(!matches(&["f[^0-9]"], "f1"));
        assert!(!matches(&["*.md", "!README.md"], "README.md"));
        assert!(matches(&["./d/"], "d"));
    }
}
