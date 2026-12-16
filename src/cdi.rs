//! CDI (Container Device Interface) spec files, read from `etc\cdi` and `var\run\cdi` of
//! the Elfo folder, which stands for the root of the host: a device named `vendor/class=name`
//! adds the environment, mounts, device nodes, groups and hooks its spec lists.

use crate::oci_hooks::{Hook, STAGES};
use crate::yaml::{self, Value};
use std::path::PathBuf;

/// What a device adds to a container.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Edits {
    pub env: Vec<(String, String)>,
    /// (host path, container path, read-only).
    pub mounts: Vec<(String, String, bool)>,
    /// `host:container` of the device nodes.
    pub devices: Vec<String>,
    pub groups: Vec<String>,
    pub hooks: Vec<Hook>,
}

#[derive(Debug)]
pub struct Device {
    /// `vendor/class=name`.
    pub name: String,
    class: String,
    /// BuildKit lets a build use it without the `device` entitlement.
    pub auto_allow: bool,
    /// The edits of the whole spec, then the ones of the device.
    pub edits: Vec<Edits>,
}

const CLASS: &str = "org.mobyproject.buildkit.device.class";
const AUTO_ALLOW: &str = "org.mobyproject.buildkit.device.autoallow";

/// The spec folders, the one with the higher priority last.
pub fn spec_dirs() -> [PathBuf; 2] {
    let root = crate::store::home();
    [
        root.join("etc").join("cdi"),
        root.join("var").join("run").join("cdi"),
    ]
}

/// The variables that carry the specs to the AppContainer child, which cannot read the folder
/// of Elfo: `ELFO_CDI_SPECS_<n>`, the pieces of the texts.
const HANDED: &str = "ELFO_CDI_SPECS_";

/// The texts of the spec files, the ones with higher priority last.
fn texts() -> Vec<String> {
    if crate::sandbox::is_child() {
        let pieces: String = (0..)
            .map_while(|i| std::env::var(format!("{HANDED}{i}")).ok())
            .collect();
        return pieces.split('\u{1}').map(str::to_string).collect();
    }
    let mut all = Vec::new();
    for dir in spec_dirs() {
        let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| ["json", "yaml"].contains(&e))
            })
            .collect();
        files.sort();
        all.extend(
            files
                .into_iter()
                .filter_map(|f| std::fs::read_to_string(f).ok()),
        );
    }
    all
}

/// Puts the specs in the environment the child about to start inherits.
///
/// # Safety
/// No other thread of this process may be running.
pub unsafe fn hand_over() {
    let all: Vec<char> = texts().join("\u{1}").chars().collect();
    // A variable holds 32767 units; a character takes at most two.
    for (i, piece) in all.chunks(16_000).enumerate() {
        let piece: String = piece.iter().filter(|c| **c != '\0').collect();
        // SAFETY: the caller's.
        unsafe { std::env::set_var(format!("{HANDED}{i}"), piece) };
    }
}

/// Whether `vendor/class` has the form of a device kind (not a path).
fn is_kind(kind: &str) -> bool {
    let word = |w: &str| {
        w.starts_with(|c: char| c.is_ascii_alphabetic())
            && w.chars()
                .all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c))
    };
    kind.split_once('/')
        .is_some_and(|(vendor, class)| word(vendor) && word(class))
}

/// Whether `text` is a qualified device name.
pub fn is_name(text: &str) -> bool {
    text.split_once('=')
        .is_some_and(|(kind, name)| is_kind(kind) && !name.is_empty())
}

fn field<'a>(v: &'a Value, name: &str) -> Option<&'a Value> {
    v.map()?.iter().find(|(k, _)| k == name).map(|(_, v)| v)
}

fn text<'a>(v: &'a Value, name: &str) -> &'a str {
    field(v, name).and_then(Value::text).unwrap_or_default()
}

fn list<'a>(v: &'a Value, name: &str) -> &'a [Value] {
    field(v, name).and_then(Value::list).unwrap_or_default()
}

/// One hook; `None` for a name that is no stage or an empty path, which CDI refuses.
fn hook(v: &Value) -> Option<Hook> {
    let words = |name: &str| {
        list(v, name)
            .iter()
            .filter_map(|x| x.text().map(str::to_string))
            .collect()
    };
    let path = text(v, "path");
    Some(Hook {
        stage: STAGES.iter().position(|s| *s == text(v, "hookName"))?,
        path: Some(path).filter(|p| !p.is_empty())?.to_string(),
        args: words("args"),
        env: words("env"),
        timeout: text(v, "timeout").parse().ok().filter(|t| *t > 0),
    })
}

/// Whether every hook of the edits is one CDI accepts.
fn hooks_valid(v: Option<&Value>) -> bool {
    v.is_none_or(|v| list(v, "hooks").iter().all(|h| hook(h).is_some()))
}

fn edits(v: Option<&Value>) -> Edits {
    let Some(v) = v else {
        return Edits::default();
    };
    let env = list(v, "env").iter().filter_map(Value::text);
    let mounts = list(v, "mounts").iter().map(|m| {
        let read_only = list(m, "options").iter().any(|o| o.text() == Some("ro"));
        let (host, container) = (text(m, "hostPath"), text(m, "containerPath"));
        (host.to_string(), container.to_string(), read_only)
    });
    let devices = list(v, "deviceNodes").iter().map(|d| {
        let path = text(d, "path");
        let host = Some(text(d, "hostPath")).filter(|h| !h.is_empty());
        format!("{}:{path}", host.unwrap_or(path))
    });
    Edits {
        env: env
            .filter_map(|e| e.split_once('='))
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        mounts: mounts.collect(),
        devices: devices.collect(),
        groups: list(v, "additionalGids")
            .iter()
            .filter_map(|g| g.text().map(str::to_string))
            .collect(),
        hooks: list(v, "hooks").iter().filter_map(hook).collect(),
    }
}

/// The devices of one spec; a file that is not a spec has none, as Docker skips it.
fn spec(text_of_file: &str) -> Vec<Device> {
    // JSON is read by the YAML parser too.
    let Ok(v) = yaml::parse(text_of_file) else {
        return Vec::new();
    };
    let kind = text(&v, "kind");
    if !is_kind(kind) || text(&v, "cdiVersion").is_empty() {
        return Vec::new();
    }
    let common = edits(field(&v, "containerEdits"));
    let annotation = |d: &Value, key: &str| {
        [d, &v]
            .into_iter()
            .filter_map(|x| field(x, "annotations"))
            .map(|a| text(a, key).to_string())
            .find(|a| !a.is_empty())
            .unwrap_or_default()
    };
    // Docker skips a spec with anything invalid in it.
    let valid = |x: &Value| hooks_valid(field(x, "containerEdits"));
    if !valid(&v) || !list(&v, "devices").iter().all(valid) {
        return Vec::new();
    }
    list(&v, "devices")
        .iter()
        .filter(|d| !text(d, "name").is_empty())
        .map(|d| Device {
            name: format!("{kind}={}", text(d, "name")),
            class: annotation(d, CLASS),
            auto_allow: annotation(d, AUTO_ALLOW) == "true",
            edits: vec![common.clone(), edits(field(d, "containerEdits"))],
        })
        .collect()
}

/// Every device of the spec folders; a later folder replaces a device of an earlier one.
pub fn devices() -> Vec<Device> {
    let mut all: Vec<Device> = Vec::new();
    for text in texts() {
        for device in spec(&text) {
            all.retain(|d| d.name != device.name);
            all.push(device);
        }
    }
    all
}

/// The devices a request names, as BuildKit matches them: `kind=name`, `kind` alone (the
/// first of the kind), `kind=*` (all of them) or the class annotation of a device.
pub fn matching(mut all: Vec<Device>, request: &str) -> Vec<Device> {
    let (kind, name) = request.split_once('=').unwrap_or((request, ""));
    if is_kind(kind) {
        let of_kind = |d: &Device| d.name.split_once('=').is_some_and(|(k, _)| k == kind);
        let found = match name {
            "" => all.iter().position(of_kind).into_iter().collect::<Vec<_>>(),
            "*" => (0..all.len()).filter(|&i| of_kind(&all[i])).collect(),
            _ => all
                .iter()
                .position(|d| d.name == request)
                .into_iter()
                .collect(),
        };
        if !found.is_empty() {
            let mut i = 0;
            all.retain(|_| {
                i += 1;
                found.contains(&(i - 1))
            });
            return all;
        }
    }
    all.retain(|d| d.class == request);
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPEC: &str = r#"{"cdiVersion":"0.6.0","kind":"elfo.test/dev",
        "annotations":{"org.mobyproject.buildkit.device.class":"probe"},
        "containerEdits":{"env":["ALL=1"]},
        "devices":[
          {"name":"a","containerEdits":{"env":["A=x=y"],
            "mounts":[{"hostPath":"C:\\data","containerPath":"/data","options":["ro","bind"]}],
            "deviceNodes":[{"path":"/dev/null"}]}},
          {"name":"b","annotations":{"org.mobyproject.buildkit.device.autoallow":"true"}}]}"#;

    #[test]
    fn hooks_keep_what_they_declare() {
        let text = r#"{"cdiVersion":"0.6.0","kind":"elfo.test/dev","devices":[{"name":"a",
            "containerEdits":{"hooks":[{"hookName":"createContainer","path":"/h",
            "args":["h","x"],"env":["A=1"],"timeout":3}]}}]}"#;
        let found = spec(text);
        let own = &found[0].edits[1].hooks[0];
        assert_eq!(
            (own.stage, own.path.as_str(), own.timeout),
            (2, "/h", Some(3))
        );
        assert_eq!(
            (own.args.len(), own.env.as_slice()),
            (2, &["A=1".to_string()][..])
        );
        assert!(spec(&text.replace("createContainer", "onStart")).is_empty());
    }

    #[test]
    fn a_spec_gives_its_devices_and_edits() {
        let all = spec(SPEC);
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].name, "elfo.test/dev=a");
        assert_eq!(all[0].edits[0].env, [("ALL".to_string(), "1".to_string())]);
        let own = &all[0].edits[1];
        assert_eq!(own.env, [("A".to_string(), "x=y".to_string())]);
        assert_eq!(
            own.mounts,
            [("C:\\data".to_string(), "/data".to_string(), true)]
        );
        assert_eq!(own.devices, ["/dev/null:/dev/null"]);
        assert!(!all[0].auto_allow && all[1].auto_allow);
        let names = |r: &str| {
            let found = matching(spec(SPEC), r);
            found.into_iter().map(|d| d.name).collect::<Vec<_>>()
        };
        assert_eq!(names("elfo.test/dev=b"), ["elfo.test/dev=b"]);
        assert_eq!(names("elfo.test/dev"), ["elfo.test/dev=a"]);
        assert_eq!(names("elfo.test/dev=*").len(), 2);
        assert_eq!(names("probe").len(), 2);
        assert!(names("elfo.test/dev=c").is_empty());
        assert!(!is_name(r"C:\a/b=c") && !is_name("/dev/null") && is_name("v.com/c=all"));
    }
}
