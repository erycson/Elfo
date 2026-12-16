//! `docker build --check` and `--call`: the build checks of BuildKit (same rule names, messages
//! and `# check=` directive) and the `outline` and `targets` requests.

use super::{Located, expand_with, located, split_words};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// The description of each rule, as BuildKit words it.
const RULES: &[(&str, &str)] = &[
    ("StageNameCasing", "Stage names should be lowercase"),
    (
        "FromAsCasing",
        "The 'as' keyword should match the case of the 'from' keyword",
    ),
    (
        "NoEmptyContinuation",
        "Empty continuation lines will become errors in a future release",
    ),
    (
        "ConsistentInstructionCasing",
        "All commands within the Dockerfile should use the same casing (either upper or lower)",
    ),
    ("DuplicateStageName", "Stage names should be unique"),
    (
        "ReservedStageName",
        "Reserved words should not be used as stage names",
    ),
    (
        "JSONArgsRecommended",
        "JSON arguments recommended for ENTRYPOINT/CMD to prevent unintended behavior related to OS signals",
    ),
    (
        "MaintainerDeprecated",
        "The MAINTAINER instruction is deprecated, use a label instead to define an image author",
    ),
    ("UndefinedArgInFrom", "FROM command must use declared ARGs"),
    (
        "WorkdirRelativePath",
        "Relative workdir without an absolute workdir declared within the build can have unexpected results if the base image changes",
    ),
    (
        "UndefinedVar",
        "Variables should be defined before their use",
    ),
    (
        "MultipleInstructionsDisallowed",
        "Multiple instructions of the same type should not be used in the same stage",
    ),
    (
        "LegacyKeyValueFormat",
        "Legacy key/value format with whitespace separator should not be used",
    ),
    (
        "RedundantTargetPlatform",
        "Setting platform to predefined $TARGETPLATFORM in FROM is redundant as this is the default behavior",
    ),
    (
        "SecretsUsedInArgOrEnv",
        "Sensitive data should not be used in the ARG or ENV commands",
    ),
    (
        "InvalidDefaultArgInFrom",
        "Default value for global ARG results in an empty or invalid base image name",
    ),
    (
        "FromPlatformFlagConstDisallowed",
        "FROM --platform flag should not use a constant value",
    ),
    (
        "ExposeProtoCasing",
        "Protocol in EXPOSE instruction should be lowercase",
    ),
    (
        "ExposeInvalidFormat",
        "EXPOSE instruction should not define an IP address or host-port mapping",
    ),
];

#[derive(Debug, PartialEq)]
pub struct Warning {
    pub rule: &'static str,
    pub detail: String,
    pub start: usize,
    pub end: usize,
}

impl Warning {
    pub fn description(&self) -> &'static str {
        RULES
            .iter()
            .find(|(r, _)| *r == self.rule)
            .map_or("", |(_, d)| d)
    }

    pub fn url(&self) -> String {
        let mut slug = String::new();
        let mut previous = ' ';
        let chars: Vec<char> = self.rule.chars().collect();
        for (i, c) in chars.iter().enumerate() {
            let next_lower = chars.get(i + 1).is_some_and(|n| n.is_lowercase());
            if c.is_uppercase() && i > 0 && (previous.is_lowercase() || next_lower) {
                slug.push('-');
            }
            slug.push(c.to_ascii_lowercase());
            previous = *c;
        }
        format!("https://docs.docker.com/go/dockerfile/rule/{slug}/")
    }
}

/// `skip=A,B;error=true`, from `# check=` or `BUILDKIT_DOCKERFILE_CHECK`.
#[derive(Default)]
struct Directive {
    skip: Vec<String>,
    error: bool,
}

impl Directive {
    fn of(text: &str, args: &[(String, String)]) -> Directive {
        let given = args
            .iter()
            .find(|(k, _)| k == "BUILDKIT_DOCKERFILE_CHECK")
            .map(|(_, v)| v.clone());
        let written = text
            .lines()
            .map_while(|l| l.trim().strip_prefix('#')?.split_once('='))
            .find(|(k, _)| k.trim().eq_ignore_ascii_case("check"))
            .map(|(_, v)| v.trim().to_string());
        let mut d = Directive::default();
        for part in given.or(written).unwrap_or_default().split(';') {
            match part.split_once('=').map(|(k, v)| (k.trim(), v.trim())) {
                Some(("skip", v)) => d.skip = v.split(',').map(|s| s.trim().into()).collect(),
                Some(("error", v)) => d.error = v == "true",
                _ => {}
            }
        }
        d
    }
}

/// The variables a string reads without a default: `$x`, `${x}`, `${x#..}`.
fn references(s: &str) -> Vec<String> {
    let c: Vec<char> = s.chars().collect();
    let (mut out, mut quote, mut i) = (Vec::new(), None, 0);
    while i < c.len() {
        match c[i] {
            '\\' => i += 1,
            x @ ('\'' | '"') => match quote {
                None => quote = Some(x),
                Some(q) if q == x => quote = None,
                _ => {}
            },
            '$' if quote != Some('\'') => {
                let braced = c.get(i + 1) == Some(&'{');
                let start = i + 1 + usize::from(braced);
                let mut j = start;
                while j < c.len() && (c[j].is_alphanumeric() || c[j] == '_') {
                    j += 1;
                }
                let defaulted = braced && matches!(c.get(j), Some(':' | '-' | '+' | '?'));
                if j > start && !c[start].is_numeric() && !defaulted {
                    out.push(c[start..j].iter().collect());
                }
                i = j.saturating_sub(1).max(i);
            }
            _ => {}
        }
        i += 1;
    }
    out
}

/// Whether a name of `ARG` or `ENV` looks like it holds a secret.
fn is_secret(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let parts: Vec<&str> = lower.split('_').collect();
    !parts.contains(&"public")
        && parts.iter().any(|p| {
            matches!(
                *p,
                "apikey"
                    | "auth"
                    | "credential"
                    | "credentials"
                    | "key"
                    | "password"
                    | "pword"
                    | "passwd"
                    | "secret"
                    | "token"
            )
        })
}

const PLATFORM_ARGS: &[&str] = &[
    "TARGETPLATFORM",
    "TARGETOS",
    "TARGETARCH",
    "TARGETVARIANT",
    "BUILDPLATFORM",
    "BUILDOS",
    "BUILDARCH",
    "BUILDVARIANT",
];

/// Always there for a `RUN`, declared or not.
const PREDEFINED: &[&str] = &[
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "FTP_PROXY",
    "NO_PROXY",
    "ALL_PROXY",
    "http_proxy",
    "https_proxy",
    "ftp_proxy",
    "no_proxy",
    "all_proxy",
    "SOURCE_DATE_EPOCH",
];

/// The `FROM` line: platform, base and stage name, as written.
struct From<'a> {
    platform: Option<&'a str>,
    base: &'a str,
    keyword: Option<&'a str>,
    name: Option<&'a str>,
}

fn from_line(rest: &str) -> From<'_> {
    let words: Vec<&str> = rest.split_whitespace().collect();
    let platform = words.iter().find_map(|w| w.strip_prefix("--platform="));
    let mut plain = words.iter().filter(|w| !w.starts_with("--")).copied();
    let base = plain.next().unwrap_or("");
    let keyword = plain.next().filter(|w| w.eq_ignore_ascii_case("as"));
    From {
        platform,
        base,
        keyword,
        name: keyword.and(plain.next()),
    }
}

/// What a stage knows as it goes.
#[derive(Default, Clone)]
struct Scope {
    vars: BTreeSet<String>,
    /// The variables of the base image are not known: none is reported as undefined.
    open: bool,
    workdir: bool,
    shell: bool,
    once: BTreeSet<&'static str>,
}

/// The checks of a Dockerfile. `env_of` gives the variables of a base image, when it can.
pub fn check(
    text: &str,
    args: &[(String, String)],
    env_of: &dyn Fn(&str) -> Option<Vec<String>>,
) -> (Vec<Warning>, bool) {
    let directive = Directive::of(text, args);
    let ins = located(text);
    let mut out: Vec<Warning> = Vec::new();
    let mut warn = |rule: &'static str, i: &Located, detail: String| {
        out.push(Warning {
            rule,
            detail,
            start: i.start,
            end: i.end,
        });
    };
    let lower = |s: &str| s.chars().all(|c| !c.is_uppercase());
    let upper = |s: &str| s.chars().all(|c| !c.is_lowercase());
    let lowers = ins.iter().filter(|i| lower(&i.keyword)).count();
    let uppers = ins.iter().filter(|i| upper(&i.keyword)).count();
    let majority_lower = lowers > uppers;
    let mut globals: BTreeMap<String, String> = BTreeMap::new();
    let mut declared: BTreeSet<String> = PLATFORM_ARGS.iter().map(|s| s.to_string()).collect();
    let mut names: Vec<(String, usize)> = Vec::new();
    let mut scopes: Vec<Scope> = Vec::new();
    for i in &ins {
        if i.blank.is_some() {
            warn("NoEmptyContinuation", i, "Empty continuation line".into());
        }
        if (majority_lower && !lower(&i.keyword)) || (!majority_lower && !upper(&i.keyword)) {
            let case = if majority_lower {
                "lowercase"
            } else {
                "uppercase"
            };
            warn(
                "ConsistentInstructionCasing",
                i,
                format!(
                    "Command '{}' should match the case of the command majority ({case})",
                    i.keyword
                ),
            );
        }
        let words = split_words(&i.rest);
        if i.name == "ARG" || i.name == "ENV" {
            let legacy = i.name == "ENV" && words.first().is_some_and(|w| !w.contains('='));
            let keys = words
                .iter()
                .take(if legacy { 1 } else { words.len() })
                .map(|w| w.split_once('=').map_or(w.as_str(), |(k, _)| k));
            for k in keys.filter(|k| is_secret(k)) {
                warn(
                    "SecretsUsedInArgOrEnv",
                    i,
                    format!(
                        "Do not use ARG or ENV instructions for sensitive data ({} \"{k}\")",
                        i.name
                    ),
                );
            }
        }
        if i.name == "FROM" {
            let from = from_line(&i.rest);
            for part in [Some(from.base), from.platform].into_iter().flatten() {
                for var in references(part) {
                    if !declared.contains(&var) {
                        warn(
                            "UndefinedArgInFrom",
                            i,
                            format!("FROM argument '{var}' is not declared"),
                        );
                    }
                }
            }
            if !references(from.base).is_empty() {
                let base = expand_with(from.base, &globals, true).unwrap_or_default();
                let bad = base.is_empty()
                    || base.starts_with([':', '/', '@'])
                    || base.ends_with([':', '/', '@', '-']);
                if bad {
                    warn(
                        "InvalidDefaultArgInFrom",
                        i,
                        format!(
                            "Default value for ARG {} results in empty or invalid base image name",
                            from.base
                        ),
                    );
                }
            }
            match from.platform {
                Some("$TARGETPLATFORM" | "${TARGETPLATFORM}") => warn(
                    "RedundantTargetPlatform",
                    i,
                    "Setting platform to predefined $TARGETPLATFORM in FROM is redundant as this is the default behavior".into(),
                ),
                Some(p) if !p.contains('$') => warn(
                    "FromPlatformFlagConstDisallowed",
                    i,
                    format!("FROM --platform flag should not use constant value \"{p}\""),
                ),
                _ => {}
            }
            if let Some(k) = from.keyword
                && ((lower(&i.keyword) && !lower(k)) || (upper(&i.keyword) && !upper(k)))
            {
                warn(
                    "FromAsCasing",
                    i,
                    format!("'{k}' and '{}' keywords' casing do not match", i.keyword),
                );
            }
            let base = expand_with(from.base, &globals, true).unwrap_or_default();
            let earlier = names
                .iter()
                .find(|(n, _)| *n == base.to_lowercase())
                .map(|(_, at)| *at);
            let mut scope = match earlier {
                Some(at) => {
                    let mut s = scopes[at].clone();
                    s.once.clear();
                    s
                }
                None => {
                    let mut s = Scope::default();
                    if base == "scratch" {
                        s.vars.insert("PATH".into());
                    } else {
                        match env_of(&base) {
                            Some(env) => s.vars.extend(env),
                            None => s.open = true,
                        }
                    }
                    s
                }
            };
            scope.vars.extend(PREDEFINED.iter().map(|s| s.to_string()));
            if let Some(name) = from.name {
                if name != name.to_lowercase() {
                    warn(
                        "StageNameCasing",
                        i,
                        format!("Stage name '{name}' should be lowercase"),
                    );
                }
                let folded = name.to_lowercase();
                if matches!(folded.as_str(), "context" | "scratch") {
                    warn(
                        "ReservedStageName",
                        i,
                        format!("'{name}' is reserved and should not be used as a stage name"),
                    );
                }
                if names.iter().any(|(n, _)| *n == folded) {
                    warn(
                        "DuplicateStageName",
                        i,
                        format!("Duplicate stage name \"{name}\", stage names should be unique"),
                    );
                }
                names.push((folded, scopes.len()));
            }
            scopes.push(scope);
            continue;
        }
        let Some(scope) = scopes.last_mut() else {
            if i.name == "ARG" {
                for w in &words {
                    let (k, v) = w.split_once('=').unwrap_or((w, ""));
                    declared.insert(k.to_string());
                    // Only the defaults say whether `FROM` holds up on its own.
                    let value = expand_with(v, &globals, true).unwrap_or_default();
                    globals.insert(k.to_string(), value);
                }
            }
            continue;
        };
        if matches!(
            i.name.as_str(),
            "ENV"
                | "ARG"
                | "LABEL"
                | "COPY"
                | "ADD"
                | "WORKDIR"
                | "USER"
                | "EXPOSE"
                | "VOLUME"
                | "STOPSIGNAL"
        ) && !scope.open
        {
            // Here-documents are not expanded by the builder itself.
            let line = i.rest.split('\n').next().unwrap_or("");
            for var in references(line) {
                if !scope.vars.contains(&var) {
                    warn(
                        "UndefinedVar",
                        i,
                        format!("Usage of undefined variable '${var}'"),
                    );
                }
            }
        }
        match i.name.as_str() {
            "ENV" | "LABEL" => {
                let legacy = words.first().is_some_and(|w| !w.contains('='));
                if legacy {
                    warn(
                        "LegacyKeyValueFormat",
                        i,
                        format!(
                            "\"{0} key=value\" should be used instead of legacy \"{0} key value\" format",
                            i.name
                        ),
                    );
                }
                if i.name == "ENV" {
                    let count = if legacy { 1 } else { words.len() };
                    for w in words.iter().take(count) {
                        let k = w.split_once('=').map_or(w.as_str(), |(k, _)| k);
                        scope.vars.insert(k.to_string());
                    }
                }
            }
            "ARG" => {
                for w in &words {
                    let k = w.split_once('=').map_or(w.as_str(), |(k, _)| k);
                    scope.vars.insert(k.to_string());
                }
            }
            "WORKDIR" => {
                let dir = i.rest.trim_matches(['"', '\'']);
                if dir.starts_with('/') || dir.starts_with('$') {
                    scope.workdir = true;
                } else if !scope.workdir {
                    warn(
                        "WorkdirRelativePath",
                        i,
                        format!(
                            "Relative workdir \"{dir}\" can have unexpected results if the base image changes"
                        ),
                    );
                }
            }
            "SHELL" => scope.shell = true,
            "MAINTAINER" => warn(
                "MaintainerDeprecated",
                i,
                "Maintainer instruction is deprecated in favor of using label".into(),
            ),
            "EXPOSE" => {
                for w in &words {
                    let (port, proto) = w.split_once('/').unwrap_or((w, ""));
                    if proto != proto.to_lowercase() {
                        warn(
                            "ExposeProtoCasing",
                            i,
                            format!(
                                "Defined protocol '{proto}' in EXPOSE instruction should be lowercase"
                            ),
                        );
                    }
                    if port.contains(':') {
                        warn(
                            "ExposeInvalidFormat",
                            i,
                            format!(
                                "EXPOSE instruction should not define an IP address or host-port mapping, found '{w}'"
                            ),
                        );
                    }
                }
            }
            "CMD" | "ENTRYPOINT" | "HEALTHCHECK" => {
                let kind = match i.name.as_str() {
                    "CMD" => "CMD",
                    "ENTRYPOINT" => "ENTRYPOINT",
                    _ => "HEALTHCHECK",
                };
                if !scope.once.insert(kind) {
                    warn(
                        "MultipleInstructionsDisallowed",
                        i,
                        format!(
                            "Multiple {kind} instructions should not be used in the same stage because only the last one will have an effect"
                        ),
                    );
                }
                if kind != "HEALTHCHECK" && !i.rest.starts_with('[') && !scope.shell {
                    warn(
                        "JSONArgsRecommended",
                        i,
                        format!(
                            "JSON arguments recommended for {kind} to prevent unintended behavior related to OS signals"
                        ),
                    );
                }
            }
            _ => {}
        }
    }
    let all = directive.skip.iter().any(|s| s == "all");
    out.retain(|w| !all && !directive.skip.iter().any(|s| s == w.rule));
    (out, directive.error)
}

/// The lines of one warning, as `docker build --check` shows them.
pub fn show(w: &Warning, file: &str, text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let mut s = format!(
        "\nWARNING: {} - {}\n{} (line {})\n{file}:{}\n--------------------\n",
        w.rule,
        w.url(),
        w.detail,
        w.start,
        w.start
    );
    let first = w.start.saturating_sub(3).max(1);
    for n in first..=(w.end + 2).min(lines.len()) {
        let mark = if n >= w.start && n <= w.end {
            ">>>"
        } else {
            "   "
        };
        s.push_str(&format!("{n:>4} | {mark} {}\n", lines[n - 1]));
    }
    s.push_str("--------------------\n");
    s
}

fn location(start: usize, end: usize) -> Value {
    json!({"sourceIndex": 0, "ranges": [{"start": {"line": start}, "end": {"line": end}}]})
}

/// The comment just above an instruction that begins with `name`: its description.
fn comment(text: &str, at: usize, name: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let mut first = at.saturating_sub(1);
    while first > 0 && lines[first - 1].trim_start().starts_with('#') {
        first -= 1;
    }
    let block: Vec<&str> = lines[first..at.saturating_sub(1)]
        .iter()
        .map(|l| l.trim_start().trim_start_matches('#').trim())
        .collect();
    let joined = block.join(" ");
    match joined.strip_prefix(name) {
        Some(rest) if rest.starts_with([' ', ':']) => rest.trim_start_matches([' ', ':']).into(),
        _ => String::new(),
    }
}

/// The answer of a request: what a client formats, and the text of it.
pub struct Answer {
    pub json: Value,
    pub text: String,
    /// The exit status of the client: 1 when the checks found something.
    pub status: u8,
}

/// `--call=check|outline|targets` (`frontend.lint`, `frontend.outline`, `frontend.targets`).
pub fn call(
    request: &str,
    text: &str,
    file: &str,
    args: &[(String, String)],
    target: Option<&str>,
    env_of: &dyn Fn(&str) -> Option<Vec<String>>,
) -> Result<Answer, String> {
    let request = request.trim_start_matches("frontend.");
    let source = json!({
        "filename": file,
        "language": "Dockerfile",
        "data": crate::registry::base64(text.as_bytes()),
    });
    let ins = located(text);
    let froms: Vec<(&Located, From)> = ins
        .iter()
        .filter(|i| i.name == "FROM")
        .map(|i| (i, from_line(&i.rest)))
        .collect();
    match request {
        "lint" | "check" => {
            let (warnings, _) = check(text, args, env_of);
            let list: Vec<Value> = warnings
                .iter()
                .map(|w| {
                    json!({
                        "ruleName": w.rule,
                        "description": w.description(),
                        "url": w.url(),
                        "detail": w.detail,
                        "level": 1,
                        "location": location(w.start, w.end),
                    })
                })
                .collect();
            let n = warnings.len();
            let mut out = match n {
                0 => "Check complete, no warnings found.\n".to_string(),
                1 => "Check complete, 1 warning has been found!\n".to_string(),
                _ => format!("Check complete, {n} warnings have been found!\n"),
            };
            for w in &warnings {
                out.push_str(&show(w, file, text));
            }
            Ok(Answer {
                json: json!({"warnings": list, "sources": [source]}),
                text: out,
                status: u8::from(n > 0),
            })
        }
        "targets" => {
            let mut out = "TARGET\tDESCRIPTION\n".to_string();
            let list: Vec<Value> = froms
                .iter()
                .enumerate()
                .map(|(n, (i, from))| {
                    let name = from.name.unwrap_or("");
                    let default = match target {
                        Some(t) => t.eq_ignore_ascii_case(name),
                        None => n + 1 == froms.len(),
                    };
                    let description = comment(text, i.start, name);
                    if !name.is_empty() || default {
                        let label = match (name, default) {
                            ("", _) => "(default)".to_string(),
                            (name, true) => format!("{name} (default)"),
                            (name, false) => name.to_string(),
                        };
                        out.push_str(&format!("{label}\t{description}\n"));
                    }
                    json!({
                        "name": name,
                        "default": default,
                        "description": description,
                        "base": from.base,
                        "platform": from.platform.unwrap_or(""),
                        "location": location(i.start, i.end),
                    })
                })
                .collect();
            Ok(Answer {
                json: json!({"targets": list, "sources": [crate::registry::base64(text.as_bytes())]}),
                text: out,
                status: 0,
            })
        }
        "outline" => Ok(outline(text, &ins, &froms, args, target)?),
        "subrequests.describe" | "describe" => {
            let names = ["frontend.outline", "frontend.targets", "frontend.lint"];
            Ok(Answer {
                json: json!(
                    names
                        .iter()
                        .map(|n| json!({"name": n, "version": "1.0.0", "type": "rpc"}))
                        .collect::<Vec<_>>()
                ),
                text: names.join("\n") + "\n",
                status: 0,
            })
        }
        other => Err(format!("unsupported frontend request: frontend.{other}")),
    }
}

/// The build arguments, secrets and agents the target stage and those it stands on read.
fn outline(
    text: &str,
    ins: &[Located],
    froms: &[(&Located, From)],
    args: &[(String, String)],
    target: Option<&str>,
) -> Result<Answer, String> {
    let mut at = match target {
        Some(t) => froms
            .iter()
            .position(|(_, f)| f.name.is_some_and(|n| n.eq_ignore_ascii_case(t)))
            .ok_or(format!("target {t} could not be found"))?,
        None => froms
            .len()
            .checked_sub(1)
            .ok_or("the Dockerfile has no FROM")?,
    };
    let name = froms[at].1.name.unwrap_or("").to_string();
    let description = comment(text, froms[at].0.start, &name);
    // The stage and the stages its base goes back to.
    let mut chain = vec![at];
    while let Some(parent) = froms[..at].iter().position(|(_, f)| {
        f.name
            .is_some_and(|n| n.eq_ignore_ascii_case(froms[at].1.base))
    }) {
        chain.insert(0, parent);
        at = parent;
    }
    let (mut found, mut secrets, mut ssh) = (Vec::new(), Vec::new(), Vec::new());
    let (mut shown, mut current) = (BTreeSet::new(), None);
    let mut stage = 0;
    for i in ins {
        if i.name == "FROM" {
            current = Some(stage);
            stage += 1;
        }
        let used = current.is_none_or(|s| chain.contains(&s));
        if !used {
            continue;
        }
        if i.name == "ARG" {
            for w in split_words(&i.rest) {
                let (k, v) = w.split_once('=').unwrap_or((&w, ""));
                if shown.insert(k.to_string()) {
                    let value = args
                        .iter()
                        .find(|(a, _)| a == k)
                        .map_or(v, |(_, v)| v.as_str());
                    found.push((
                        k.to_string(),
                        comment(text, i.start, k),
                        value.to_string(),
                        i,
                    ));
                }
            }
        }
        if i.name != "RUN" {
            continue;
        }
        let mounts = i
            .rest
            .split_whitespace()
            .map_while(|w| w.strip_prefix("--"));
        for flag in mounts.filter_map(|f| f.strip_prefix("mount=")) {
            let field = |key: &str| {
                flag.split(',')
                    .find_map(|p| p.split_once('=').filter(|(k, _)| *k == key))
                    .map(|(_, v)| v)
            };
            let required = field("required") == Some("true");
            let entry = |id: &str| json!({"name": id, "required": required, "location": location(i.start, i.end)});
            match field("type") {
                Some("secret") => {
                    let target = field("target").or(field("dst")).unwrap_or("");
                    let id =
                        field("id").unwrap_or_else(|| target.rsplit('/').next().unwrap_or(target));
                    secrets.push((id.to_string(), required, entry(id)));
                }
                Some("ssh") => {
                    let id = field("id").unwrap_or("default");
                    ssh.push((id.to_string(), required, entry(id)));
                }
                _ => {}
            }
        }
    }
    let mut out = String::new();
    if !name.is_empty() {
        out.push_str(&format!("TARGET:      {name}\n"));
    }
    if !description.is_empty() {
        out.push_str(&format!("DESCRIPTION: {description}\n"));
    }
    if !found.is_empty() {
        out.push_str("\nBUILD ARG\tVALUE\tDESCRIPTION\n");
        for (k, d, v, _) in &found {
            out.push_str(&format!("{k}\t{v}\t{d}\n"));
        }
    }
    for (title, list) in [("SECRET", &secrets), ("SSH", &ssh)] {
        if !list.is_empty() {
            out.push_str(&format!("\n{title}\tREQUIRED\n"));
            for (id, required, _) in list {
                out.push_str(&format!("{id}\t{required}\n"));
            }
        }
    }
    let args: Vec<Value> = found
        .iter()
        .map(|(k, d, v, i)| {
            json!({"name": k, "description": d, "value": v, "location": location(i.start, i.end)})
        })
        .collect();
    Ok(Answer {
        json: json!({
            "name": name,
            "description": description,
            "args": args,
            "secrets": secrets.iter().map(|s| s.2.clone()).collect::<Vec<_>>(),
            "ssh": ssh.iter().map(|s| s.2.clone()).collect::<Vec<_>>(),
            "sources": [crate::registry::base64(text.as_bytes())],
        }),
        text: out,
        status: 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(text: &str) -> Vec<&'static str> {
        check(text, &[], &|_| Some(vec!["PATH".to_string()]))
            .0
            .iter()
            .map(|w| w.rule)
            .collect()
    }

    #[test]
    fn the_checks_of_buildkit_are_found() {
        let text = "ARG V\nFROM alpine:${V} as Build\nMAINTAINER me\nenv A b\nENV API_TOKEN=x\n\
                    WORKDIR app\nRUN echo $nothing \\\n\n  done\nCOPY $gone /x\nCMD a\nCMD [\"b\"]\n\
                    EXPOSE 80/TCP\n";
        let found = rules(text);
        for rule in [
            "InvalidDefaultArgInFrom",
            "StageNameCasing",
            "FromAsCasing",
            "MaintainerDeprecated",
            "ConsistentInstructionCasing",
            "LegacyKeyValueFormat",
            "SecretsUsedInArgOrEnv",
            "WorkdirRelativePath",
            "NoEmptyContinuation",
            "UndefinedVar",
            "JSONArgsRecommended",
            "MultipleInstructionsDisallowed",
            "ExposeProtoCasing",
        ] {
            assert!(found.contains(&rule), "{rule} in {found:?}");
        }
        assert_eq!(found.iter().filter(|r| **r == "UndefinedVar").count(), 1);
        assert_eq!(rules("# check=skip=all\nfrom a as B\n"), [""; 0]);
        assert_eq!(
            rules("FROM a AS b\nARG X\nENV Y=$X Z=${N:-1}\nCMD [\"x\"]\n"),
            [""; 0]
        );
        let w = Warning {
            rule: "JSONArgsRecommended",
            detail: String::new(),
            start: 1,
            end: 1,
        };
        assert!(w.url().ends_with("/json-args-recommended/"), "{}", w.url());
    }

    #[test]
    fn targets_and_outline_name_what_a_stage_reads() {
        let text = "ARG V=1\n# base the tools\nFROM a:$V AS base\nRUN --mount=type=secret,id=k,required=true true\n\
                    FROM base AS app\nARG W\nRUN --mount=type=ssh true\n";
        let ask = |r| call(r, text, "Dockerfile", &[], None, &|_| None).expect("answer");
        let targets = ask("frontend.targets").json;
        assert_eq!(targets["targets"][0]["description"], "the tools");
        assert_eq!(targets["targets"][1]["default"], true);
        let outline = ask("frontend.outline").json;
        assert_eq!(outline["args"][1]["name"], "W");
        assert_eq!(outline["secrets"][0]["name"], "k");
        assert_eq!(outline["ssh"][0]["name"], "default");
    }
}
