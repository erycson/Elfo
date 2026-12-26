//! The containers of the gateway API (`NewContainer`, `ExecProcess`): as in BuildKit, the first
//! process is the container's init and the others are exec'd into it.

use super::Nodes;
use crate::api::grpc::{self, Call};
use crate::api::proto::{self, Writer};
use crate::image::{self, Config, Node};
use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

struct Container {
    /// Its name among Elfo's containers.
    name: String,
    folder: PathBuf,
    flags: Vec<String>,
    /// Sockets of forwarded SSH agents: (guest path and mode, host pipe).
    forward: Vec<(String, String)>,
    /// Whether its init was started.
    started: bool,
    /// The `--secret`s of the build, for the variables of a process.
    secrets: Secrets,
    /// Window sizes of the exec'd terminals.
    sizes: Vec<PathBuf>,
}

pub type Secrets = Vec<(String, PathBuf)>;

/// The value of a secret: given to the build or served by its client.
fn secret(secrets: &Secrets, id: &str) -> Option<Vec<u8>> {
    match secrets.iter().find(|(k, _)| k == id) {
        Some((_, file)) => std::fs::read(file).ok(),
        None => super::gateway::ask("secret", id),
    }
}

/// Where a `resize` of a process's terminal goes.
enum Terminal {
    None,
    Init,
    Exec(PathBuf),
}

/// The init takes a moment to be there for an `exec`.
fn wait_running(name: &str) {
    for _ in 0..200 {
        if crate::containers::running(name).is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

#[derive(Default)]
pub struct Containers(Mutex<HashMap<String, Container>>);

fn elfo() -> io::Result<Command> {
    let mut command = Command::new(std::env::current_exe()?);
    command.env_remove(crate::progress::VAR);
    command.env_remove("ELFO_DUMP");
    Ok(command)
}

impl Containers {
    pub fn create(
        &self,
        id: &str,
        nodes: Nodes,
        flags: Vec<String>,
        forward: Vec<(String, String)>,
        secrets: Secrets,
    ) -> Result<(), String> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let name = format!(
            "buildkit-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let folder = crate::store::home().join("tmp").join(&name);
        let failed = |e: io::Error| format!("{}: {e}", folder.display());
        std::fs::create_dir_all(&folder).map_err(failed)?;
        let files: Vec<Node> = nodes.into_values().collect();
        let layer = image::layer_of(&files);
        let packed = image::pack(&layer, &Config::default(), None);
        std::fs::write(folder.join("img.tar"), packed).map_err(failed)?;
        let container = Container {
            name,
            folder,
            flags,
            forward,
            started: false,
            secrets,
            sizes: Vec::new(),
        };
        self.0
            .lock()
            .expect("containers")
            .insert(id.to_string(), container);
        Ok(())
    }

    pub fn release(&self, id: &str) {
        let Some(c) = self.0.lock().expect("containers").remove(id) else {
            return;
        };
        if c.started
            && let Ok(mut command) = elfo()
        {
            let _ = command
                .args(["rm", "-f", &c.name])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        for file in &c.sizes {
            let _ = std::fs::remove_file(file);
        }
        let _ = std::fs::remove_file(c.folder.join("img.tar"));
        let _ = std::fs::remove_dir(&c.folder);
    }

    /// The command of one process, the name of its container and its terminal.
    fn command(&self, init: &[u8]) -> Result<(Command, String, Terminal), String> {
        let id = proto::string(init, 1);
        let meta = proto::bytes(init, 2);
        let tty = proto::uint(init, 4) == 1;
        let mut command = elfo().map_err(|e| e.to_string())?;
        let mut all = self.0.lock().expect("containers");
        let c = all
            .get_mut(&id)
            .ok_or_else(|| format!("no such container: {id}"))?;
        let name = c.name.clone();
        let first = !c.started;
        c.started = true;
        let terminal = match (tty, first) {
            (false, _) => Terminal::None,
            (true, true) => Terminal::Init,
            (true, false) => {
                let file = c.folder.join(format!("{}.size", c.sizes.len()));
                c.sizes.push(file.clone());
                Terminal::Exec(file)
            }
        };
        if tty {
            // A simulated terminal over the pipes, as `run -t` gives.
            command.env("ELFO_TTY", "1");
        }
        if first {
            command.args(["run", "-i", "--name", &name]).args(&c.flags);
            if proto::uint(init, 5) == 1 {
                command.arg("--privileged");
            }
            let lines: String = c
                .forward
                .iter()
                .map(|(guest, host)| format!("{host}\t{guest}\n"))
                .collect();
            command.env(crate::forward::VAR, lines);
        } else {
            command.args(["exec", "-i"]);
            if let Terminal::Exec(file) = &terminal {
                command.arg("-t").env(crate::tty::VAR_SIZE, file);
            }
        }
        for env in proto::all(meta, 2) {
            command.arg("-e").arg(String::from_utf8_lossy(env).as_ref());
        }
        // The value goes through the environment, never on a command line.
        for wanted in proto::all(init, 6) {
            let (id, variable) = (proto::string(wanted, 1), proto::string(wanted, 2));
            match secret(&c.secrets, &id) {
                Some(value) => {
                    command.env(&variable, String::from_utf8_lossy(&value).as_ref());
                    command.args(["-e", &variable]);
                }
                None if proto::uint(wanted, 3) != 0 => {}
                None => return Err(format!("secret {id}: not found")),
            }
        }
        let cwd = proto::string(meta, 3);
        if !cwd.is_empty() {
            command.args(["-w", &cwd]);
        }
        let user = proto::string(meta, 4);
        if !user.is_empty() {
            command.args(["-u", &user]);
        }
        if first {
            command.arg(c.folder.join("img.tar"));
        } else {
            command.arg(&name);
        }
        for arg in proto::all(meta, 1) {
            command.arg(String::from_utf8_lossy(arg).as_ref());
        }
        drop(all);
        if !first {
            wait_running(&name);
        }
        Ok((command, name, terminal))
    }

    /// One `ExecProcess` stream.
    pub fn exec(self: &Arc<Self>, mut call: Call) {
        let Ok(Some(first)) = call.recv() else { return };
        let process = proto::string(&first, 1);
        let spawned =
            self.command(proto::bytes(&first, 2))
                .and_then(|(mut command, name, terminal)| {
                    let child = command
                        .stdin(Stdio::piped())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::piped())
                        .spawn()
                        .map_err(|e| e.to_string())?;
                    Ok((child, name, terminal))
                });
        let (mut child, name, terminal) = match spawned {
            Ok(s) => s,
            Err(e) => {
                let _ = call.end(grpc::UNKNOWN, &e);
                return;
            }
        };
        // Messages carry the process's id and one field.
        let message = |field: u32, value: Writer| {
            let mut m = Writer::new();
            m.string(1, &process).message(field, &value);
            m.0
        };
        if call.send(&message(5, Writer::new())).is_err() {
            return;
        }
        let mut requests = call.another();
        let mut stdin = child.stdin.take();
        std::thread::spawn(move || {
            while let Ok(Some(m)) = requests.recv() {
                if let Some(file) = proto::all(&m, 3).last() {
                    let data = proto::bytes(file, 3);
                    if let Some(to) = &mut stdin
                        && !data.is_empty()
                        && to.write_all(data).is_err()
                    {
                        stdin = None;
                    }
                    if proto::uint(file, 2) != 0 {
                        stdin = None;
                    }
                }
                if let Some(window) = proto::all(&m, 4).last() {
                    let (rows, cols) = (proto::uint(window, 1), proto::uint(window, 2));
                    match &terminal {
                        Terminal::Init => crate::engine::resize(&name, rows, cols),
                        Terminal::Exec(file) => {
                            let _ = std::fs::write(file, format!("{rows} {cols}"));
                        }
                        Terminal::None => {}
                    }
                }
                if let Some(signal) = proto::all(&m, 8).last()
                    && let Ok(mut command) = elfo()
                {
                    let signal = proto::string(signal, 1);
                    let _ = command
                        .args(["kill", "-s", &signal, &name])
                        .stdout(Stdio::null())
                        .status();
                }
            }
        });
        let answers = Mutex::new(call);
        let follow = |fd: u64, from: &mut dyn Read| {
            let mut buf = [0u8; 32 << 10];
            loop {
                let n = from.read(&mut buf).unwrap_or(0);
                let mut file = Writer::new();
                file.uint(1, fd)
                    .uint(2, u64::from(n == 0))
                    .bytes(3, &buf[..n]);
                let sent = answers.lock().expect("exec").send(&message(3, file));
                if n == 0 || sent.is_err() {
                    break;
                }
            }
        };
        let (mut out, mut err) = (
            child.stdout.take().expect("piped"),
            child.stderr.take().expect("piped"),
        );
        std::thread::scope(|s| {
            s.spawn(|| follow(1, &mut out));
            s.spawn(|| follow(2, &mut err));
        });
        let code = child.wait().ok().and_then(|s| s.code()).unwrap_or(-1);
        let mut exit = Writer::new();
        exit.uint(1, u64::from(code.unsigned_abs()));
        let mut call = answers.into_inner().expect("exec");
        let _ = call.send(&message(6, exit));
        let _ = call.send(&message(7, Writer::new()));
        let _ = call.end(0, "");
    }
}
