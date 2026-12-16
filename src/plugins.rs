//! The host programs Compose calls: provider plugins and Docker Model Runner.

use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Command, Stdio};

const EXTENSIONS: &[&str] = &["exe", "cmd", "bat"];

/// Where Docker looks for CLI plugins, the folder of the user first.
fn plugin_folders() -> Vec<PathBuf> {
    let var = |k: &str| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    let config = var("DOCKER_CONFIG").or_else(|| var("USERPROFILE").map(|p| p.join(".docker")));
    let mut out = Vec::new();
    if let Some(config) = config {
        out.push(config.join("cli-plugins"));
        let extra = std::fs::read_to_string(config.join("config.json"))
            .ok()
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok());
        if let Some(list) = extra
            .as_ref()
            .and_then(|v| v["cliPluginsExtraDirs"].as_array())
        {
            out.extend(list.iter().filter_map(|d| d.as_str()).map(PathBuf::from));
        }
    }
    for base in ["ProgramData", "ProgramFiles"] {
        if let Some(b) = var(base) {
            out.push(b.join("Docker").join("cli-plugins"));
        }
    }
    if let Some(b) = var("ProgramFiles") {
        out.push(b.join(r"Docker\Docker\resources\cli-plugins"));
    }
    out
}

/// The program of plugin `name`: the CLI plugin `docker-<name>`, or `<name>` in the PATH.
pub fn find(name: &str) -> Option<PathBuf> {
    if name.is_empty() || name == "compose" || name.contains(['/', '\\', ':']) {
        return None;
    }
    let in_folder = |dir: PathBuf, file: &str| {
        EXTENSIONS
            .iter()
            .map(|e| dir.join(format!("{file}.{e}")))
            .find(|p| p.is_file())
    };
    let plugin = format!("docker-{name}");
    plugin_folders()
        .into_iter()
        .find_map(|d| in_folder(d, &plugin))
        .or_else(|| {
            let path = std::env::var_os("PATH")?;
            std::env::split_paths(&path)
                .filter(|d| d.is_absolute())
                .find_map(|d| in_folder(d, name))
        })
}

/// What a provider plugin answered.
#[derive(Debug, Default, PartialEq)]
pub struct Answer {
    /// Variables for the services that depend on the provider: (name, value, with its prefix).
    pub variables: Vec<(String, String, bool)>,
    pub error: Option<String>,
}

/// One line of the protocol; what is to be shown is returned.
fn message(line: &str, answer: &mut Answer) -> Result<Option<String>, String> {
    let invalid = || format!("invalid response from plugin: {line}");
    let v: serde_json::Value = serde_json::from_str(line).map_err(|_| invalid())?;
    let text = v["message"].as_str().unwrap_or("").to_string();
    match v["type"].as_str() {
        Some("info") => return Ok(Some(text)),
        Some("error") => answer.error = Some(text),
        Some(kind @ ("setenv" | "rawsetenv")) => {
            let (k, value) = text.split_once('=').ok_or_else(invalid)?;
            answer
                .variables
                .push((k.to_string(), value.to_string(), kind == "setenv"));
        }
        Some("debug") => {}
        _ => return Err(invalid()),
    }
    Ok(None)
}

/// The options to give `command`: those its metadata lists, or all without metadata.
fn arguments(
    metadata: &serde_json::Value,
    command: &str,
    options: &[(String, String)],
) -> Result<Vec<String>, String> {
    let parameters = metadata[command]["parameters"].as_array();
    let described = ["up", "down"]
        .iter()
        .any(|c| metadata[*c]["parameters"].is_array());
    let name = |p: &serde_json::Value| p["name"].as_str().unwrap_or("").to_string();
    for p in parameters.into_iter().flatten() {
        if p["required"].as_bool() == Some(true) && !options.iter().any(|o| o.0 == name(p)) {
            return Err(format!("required parameter \"{}\" is missing", name(p)));
        }
    }
    Ok(options
        .iter()
        .filter(|(k, _)| !described || parameters.into_iter().flatten().any(|p| name(p) == *k))
        .map(|(k, v)| format!("--{k}={v}"))
        .collect())
}

/// `docker-<kind> compose --project-name=<project> <up|down> --key=value <service>`.
pub fn provider(
    kind: &str,
    project: &str,
    service: &str,
    command: &str,
    options: &[(String, String)],
    env: &[(String, String)],
    say: &dyn Fn(&str),
) -> Result<Answer, String> {
    let program = find(kind).ok_or_else(|| format!("unknown provider type \"{kind}\""))?;
    let run = || {
        let mut c = Command::new(&program);
        c.arg("compose").envs(env.iter().map(|(k, v)| (k, v)));
        c.stdin(Stdio::null());
        c
    };
    let metadata = run()
        .arg("metadata")
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| serde_json::from_slice(&o.stdout).ok())
        .unwrap_or_default();
    let args = arguments(&metadata, command, options)?;
    let mut child = run()
        .arg(format!("--project-name={project}"))
        .arg(command)
        .args(args)
        .arg(service)
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{}: {e}", program.display()))?;
    let mut answer = Answer::default();
    let mut invalid = None;
    if let Some(out) = child.stdout.take() {
        // Read to the end even after a bad line, so the plugin is not left writing.
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            if line.trim().is_empty() {
                continue;
            }
            match message(line.trim(), &mut answer) {
                Ok(Some(info)) => say(&info),
                Ok(None) => {}
                Err(e) => invalid = invalid.or(Some(e)),
            }
        }
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    if let Some(e) = answer.error.take().or(invalid) {
        return Err(e);
    }
    if !status.success() {
        return Err(format!("the plugin failed: {status}"));
    }
    Ok(answer)
}

/// A model of the top-level `models`.
#[derive(Debug, Clone, Default)]
pub struct Model {
    pub model: String,
    pub context_size: Option<u64>,
    pub runtime_flags: Vec<String>,
}

fn runner() -> Result<PathBuf, String> {
    find("model").ok_or_else(|| {
        "Docker Model Runner is not available: the `docker model` plugin was not found".to_string()
    })
}

/// Pulls the model if it is not there, and configures it.
pub fn ensure_model(m: &Model, say: &dyn Fn(&str)) -> Result<(), String> {
    let program = runner()?;
    let run = |args: &[String], quiet: bool| {
        let mut c = Command::new(&program);
        c.args(args).stdin(Stdio::null());
        if quiet {
            c.stdout(Stdio::null()).stderr(Stdio::null());
        }
        c.status()
            .map_err(|e| format!("{}: {e}", program.display()))
    };
    let words = |w: &[&str]| w.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
    if !run(&words(&["inspect", &m.model]), true)?.success() {
        say(&format!("Model {}  Pulling", m.model));
        if !run(&words(&["pull", &m.model]), false)?.success() {
            return Err(format!("failed to pull model {}", m.model));
        }
    }
    if m.context_size.is_some() || !m.runtime_flags.is_empty() {
        let mut args = words(&["configure"]);
        if let Some(n) = m.context_size {
            args.push(format!("--context-size={n}"));
        }
        args.push(m.model.clone());
        if !m.runtime_flags.is_empty() {
            args.push("--".to_string());
            args.extend(m.runtime_flags.iter().cloned());
        }
        if !run(&args, false)?.success() {
            return Err(format!("failed to configure model {}", m.model));
        }
    }
    Ok(())
}

/// The URL of the runner, as `docker model status --json` gives it.
pub fn model_endpoint() -> Result<String, String> {
    let program = runner()?;
    let out = Command::new(&program)
        .args(["status", "--json"])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("{}: {e}", program.display()))?;
    serde_json::from_slice::<serde_json::Value>(&out.stdout)
        .ok()
        .and_then(|v| v["endpoint"].as_str().map(str::to_string))
        .filter(|_| out.status.success())
        .ok_or_else(|| "Docker Model Runner is not running (`docker model status`)".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocol_and_parameters() {
        let mut a = Answer::default();
        assert_eq!(
            message(r#"{"type":"info","message":"hi"}"#, &mut a),
            Ok(Some("hi".to_string()))
        );
        message(r#"{"type":"setenv","message":"URL=a=b"}"#, &mut a).expect("setenv");
        message(r#"{"type":"rawsetenv","message":"X=1"}"#, &mut a).expect("rawsetenv");
        assert_eq!(
            a.variables,
            [
                ("URL".to_string(), "a=b".to_string(), true),
                ("X".to_string(), "1".to_string(), false)
            ]
        );
        assert!(message("not json", &mut a).is_err());
        let options = [
            ("type".to_string(), "mysql".to_string()),
            ("extra".to_string(), "1".to_string()),
        ];
        let none = serde_json::Value::Null;
        assert_eq!(
            arguments(&none, "up", &options).expect("all"),
            ["--type=mysql", "--extra=1"]
        );
        let meta = serde_json::json!({"up": {"parameters": [{"name": "type", "required": true}]},
                                      "down": {"parameters": []}});
        assert_eq!(
            arguments(&meta, "up", &options).expect("listed"),
            ["--type=mysql"]
        );
        assert!(arguments(&meta, "down", &options).expect("none").is_empty());
        assert!(arguments(&meta, "up", &[]).is_err());
    }
}
