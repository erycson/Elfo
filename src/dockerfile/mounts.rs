//! `RUN --mount`: what is put on the stage for one command and taken away after it.

use super::{Nodes, Request, dirs_until, normalize, put};
use crate::files::{S_IFDIR, S_IFMT, S_IFREG};
use std::fs::File;

/// One `--mount` value.
#[derive(Default)]
pub struct Mount {
    pub kind: String,
    pub id: String,
    pub target: String,
    pub source: String,
    pub from: String,
    pub env: String,
    pub sharing: String,
    pub required: bool,
    pub mode: Option<u32>,
    pub uid: u32,
    pub gid: u32,
}

impl Mount {
    pub fn parse(text: &str) -> Result<Mount, String> {
        let mut m = Mount {
            kind: "bind".into(),
            ..Mount::default()
        };
        for kv in text.split(',') {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            let number = || v.parse().map_err(|_| format!("--mount {kv}: not a number"));
            match k {
                "type" => m.kind = v.into(),
                "id" => m.id = v.into(),
                "target" | "dst" | "destination" => m.target = v.into(),
                "source" | "src" => m.source = v.into(),
                "from" => m.from = v.into(),
                "env" => m.env = v.into(),
                "sharing" => m.sharing = v.into(),
                "required" => m.required = v != "false",
                "mode" => {
                    m.mode = Some(
                        u32::from_str_radix(v, 8)
                            .map_err(|_| format!("--mount {kv}: not a mode"))?,
                    );
                }
                "uid" => m.uid = number()?,
                "gid" => m.gid = number()?,
                "readonly" | "ro" | "readwrite" | "rw" | "size" => {}
                _ => return Err(format!("unexpected key '{k}' in '{kv}'")),
            }
        }
        Ok(m)
    }
}

/// What the mounts of one `RUN` added, to be taken back afterwards.
#[derive(Default)]
pub struct Mounted {
    /// Paths whose content goes back to what it was.
    pub targets: Vec<String>,
    /// Paths that are no part of the cache key (secrets and cache folders).
    pub unkeyed: Vec<String>,
    /// Variables of the command alone (`secret,env=`).
    pub env: Vec<(String, String)>,
    /// Sockets of a forwarded SSH agent: (guest path, host pipe).
    pub forward: Vec<(String, String)>,
    /// Cache folders to keep again: their target, their file and the lock held on it.
    caches: Vec<(String, std::path::PathBuf, File)>,
}

fn at(workdir: &str, target: &str) -> String {
    if target.starts_with('/') {
        normalize(target)
    } else {
        normalize(&format!("{workdir}/{target}"))
    }
}

/// Puts `source` of a tree (a file or a folder) on `target`.
fn graft(nodes: &mut Nodes, from: &Nodes, source: &str, target: &str) -> Result<(), String> {
    let source = normalize(source);
    if !from.contains_key(&source) && source != "/" {
        return Err(format!("{source}: does not exist"));
    }
    super::copy_of_nodes(nodes, from, &source, target, None)
}

/// The file that keeps the cache folder of this id, next to the build cache (and pruned with it).
fn cache_file(id: &str) -> std::path::PathBuf {
    crate::build_cache::dir().join(format!("mount-{}.tar", crate::sha256::hex(id.as_bytes())))
}

impl Mounted {
    /// Mounts `m` on the stage. `tree` gives the files of a `from=` (or of the context).
    pub fn add(
        &mut self,
        nodes: &mut Nodes,
        m: &Mount,
        workdir: &str,
        p: &Request,
        tree: &mut dyn FnMut(&str, &str) -> Result<Nodes, String>,
    ) -> Result<(), String> {
        match m.kind.as_str() {
            "secret" => {
                let id = if m.id.is_empty() {
                    m.target.rsplit('/').next().unwrap_or("").to_string()
                } else {
                    m.id.clone()
                };
                let data = match p.secrets.iter().find(|(k, _)| *k == id) {
                    Some((_, file)) => {
                        std::fs::read(file).map_err(|e| format!("{}: {e}", file.display()))?
                    }
                    None => match super::gateway::ask("secret", &id) {
                        Some(data) => data,
                        None if m.required => return Err(format!("secret {id}: not found")),
                        None => return Ok(()),
                    },
                };
                if !m.env.is_empty() {
                    let value = String::from_utf8_lossy(&data).into_owned();
                    self.env.push((m.env.clone(), value));
                    if m.target.is_empty() {
                        return Ok(());
                    }
                }
                let target = if m.target.is_empty() {
                    format!("/run/secrets/{id}")
                } else {
                    at(workdir, &m.target)
                };
                let mode = S_IFREG | m.mode.unwrap_or(0o400);
                put(nodes, &target, mode, m.uid, m.gid, data.into());
                self.unkeyed.push(target.clone());
                self.targets.push(target);
            }
            "ssh" => {
                let id = if m.id.is_empty() { "default" } else { &m.id };
                let given = p.ssh.iter().find(|(k, _)| k == id);
                let Some(pipe) = given.map(|(_, pipe)| pipe.clone()).or_else(|| {
                    let pipe = super::gateway::ask("ssh", id)?;
                    String::from_utf8(pipe).ok()
                }) else {
                    return if m.required {
                        Err(format!("unset ssh forward key {id}"))
                    } else {
                        Ok(())
                    };
                };
                let target = if m.target.is_empty() {
                    format!("/run/buildkit/ssh_agent.{}", self.forward.len())
                } else {
                    at(workdir, &m.target)
                };
                // The socket and the folders made for it go away with the step.
                let mut made = target.as_str();
                while let Some((parent, _)) = made.rsplit_once('/')
                    && !parent.is_empty()
                    && !nodes.contains_key(parent)
                {
                    made = parent;
                }
                self.targets.push(made.to_string());
                self.unkeyed.push(made.to_string());
                let mode = m.mode.unwrap_or(0o600);
                let owned = format!("{target}\t{mode}\t{}\t{}", m.uid, m.gid);
                self.forward.push((owned, pipe));
            }
            "tmpfs" | "cache" | "bind" => {
                if m.target.is_empty() {
                    return Err(format!("--mount type={}: needs a target", m.kind));
                }
                let target = at(workdir, &m.target);
                if m.kind == "tmpfs" {
                    dirs_until(nodes, &target);
                } else if m.kind == "bind" {
                    let from = tree(&m.from, &m.source)?;
                    graft(nodes, &from, &m.source, &target)?;
                } else {
                    self.cache(nodes, m, &target, tree)?;
                }
                self.targets.push(target);
            }
            other => return Err(format!("unsupported mount type \"{other}\"")),
        }
        Ok(())
    }

    fn cache(
        &mut self,
        nodes: &mut Nodes,
        m: &Mount,
        target: &str,
        tree: &mut dyn FnMut(&str, &str) -> Result<Nodes, String>,
    ) -> Result<(), String> {
        let id = if m.id.is_empty() { target } else { &m.id };
        let file = cache_file(id);
        let failed = |e: std::io::Error| format!("cache mount {id}: {e}");
        std::fs::create_dir_all(crate::build_cache::dir()).map_err(failed)?;
        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(file.with_extension("lock"))
            .map_err(failed)?;
        // `private`: a build that finds the folder in use gets an empty one of its own.
        let own = m.sharing == "private" && lock.try_lock().is_err();
        if m.sharing != "private" {
            lock.lock().map_err(failed)?;
        }
        dirs_until(nodes, target);
        if let Some(n) = nodes.get_mut(target) {
            n.mode = S_IFDIR | m.mode.unwrap_or(n.mode & !S_IFMT);
            (n.uid, n.gid) = (m.uid, m.gid);
        }
        match std::fs::read(&file) {
            Ok(layer) if !own => {
                let below = format!("{target}/");
                nodes.retain(|c, _| !c.starts_with(&below));
                let mut kept = Nodes::new();
                crate::image::apply_layer(&crate::tar::read(&layer)?, &mut kept)?;
                for (c, n) in kept {
                    put(nodes, &format!("{target}{c}"), n.mode, n.uid, n.gid, n.data);
                }
            }
            _ => {
                if !m.from.is_empty() || !m.source.is_empty() {
                    let from = tree(&m.from, &m.source)?;
                    graft(nodes, &from, &m.source, target)?;
                }
            }
        }
        self.unkeyed.push(target.to_string());
        if !own {
            self.caches.push((target.to_string(), file, lock));
        }
        Ok(())
    }

    /// Keeps what the command left in its cache folders.
    pub fn save_caches(&self, after: &Nodes) {
        for (target, file, _) in &self.caches {
            let below = format!("{target}/");
            let inside: Vec<_> = after
                .range(below.clone()..)
                .take_while(|(c, _)| c.starts_with(&below))
                .map(|(c, n)| {
                    let mut n = n.clone();
                    n.path = c[target.len()..].to_string();
                    n
                })
                .collect();
            let part = file.with_extension(std::process::id().to_string());
            let saved = std::fs::write(&part, crate::image::layer_of(&inside))
                .and_then(|()| std::fs::rename(&part, file));
            if let Err(e) = saved {
                eprintln!("[loader] warning: cache mount: {e}");
            }
        }
    }

    /// Takes the mounts off: each target goes back to what `before` had there.
    pub fn remove(&self, nodes: &mut Nodes, before: &Nodes) {
        for t in &self.targets {
            let below = format!("{t}/");
            nodes.retain(|c, _| c != t && !c.starts_with(&below));
            for (c, n) in before {
                if c == t || c.starts_with(&below) {
                    nodes.insert(c.clone(), n.clone());
                }
            }
            // The folders that were only made to hold the mount point go too.
            let mut folder = super::parent(t);
            while folder != "/" && !before.contains_key(folder) {
                let below = format!("{folder}/");
                if nodes
                    .range(below.clone()..)
                    .next()
                    .is_some_and(|(c, _)| c.starts_with(&below))
                {
                    break;
                }
                nodes.remove(folder);
                folder = super::parent(folder);
            }
        }
    }
}
