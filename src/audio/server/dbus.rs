//! `module-dbus-protocol`: D-Bus between a program and the server, without a bus, with what the
//! equalizer offers there (`org.PulseAudio.Ext.Equalizing1`, as `qpaeq` uses it).

use super::equalizer::{Curve, Equalizer};
use super::*;
use std::collections::BTreeMap;

pub use crate::audio::DBUS_SOCKET as SOCKET;

/// What the daemon has on the session bus, where clients ask for its address.
const BUS_NAME: &str = "org.PulseAudio1";
const LOOKUP: &str = "/org/pulseaudio/server_lookup1";
const LOOKUP_IFACE: &str = "org.PulseAudio.ServerLookup1";

const CORE: &str = "/org/pulseaudio/core1";
const CORE_IFACE: &str = "org.PulseAudio.Core1";
const DEVICE_IFACE: &str = "org.PulseAudio.Core1.Device";
const MANAGER: &str = "/org/pulseaudio/equalizing1";
const MANAGER_IFACE: &str = "org.PulseAudio.Ext.Equalizing1.Manager";
const EQUALIZER_IFACE: &str = "org.PulseAudio.Ext.Equalizing1.Equalizer";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const PROFILES_FILE: &str = "/root/.config/pulse/elfo-equalizer-presets";
const MAX_MESSAGE: usize = 1 << 20;

const METHOD_CALL: u8 = 1;
const METHOD_RETURN: u8 = 2;
const ERROR_MESSAGE: u8 = 3;
const SIGNAL: u8 = 4;
const NO_REPLY_EXPECTED: u8 = 1;

pub struct Peer {
    pub fd: u64,
    input: Vec<u8>,
    pub output: Vec<u8>,
    /// Past the authentication, speaking messages.
    begun: bool,
    /// The connection the daemon made to the session bus.
    bus: bool,
    /// The signals asked for with `ListenForSignal`, by their full name; empty is all.
    signals: Vec<String>,
    serial: u32,
}

/// A value of a message.
enum Value {
    U32(u32),
    Double(f64),
    Str(String),
    Path(String),
    Doubles(Vec<f64>),
    Strs(Vec<String>),
    Paths(Vec<String>),
    Variant(Box<Value>),
    /// `a{sv}`, the answer of `GetAll`.
    Dict(Vec<(String, Value)>),
}

impl Value {
    fn signature(&self) -> &'static str {
        match self {
            Value::U32(_) => "u",
            Value::Double(_) => "d",
            Value::Str(_) => "s",
            Value::Path(_) => "o",
            Value::Doubles(_) => "ad",
            Value::Strs(_) => "as",
            Value::Paths(_) => "ao",
            Value::Variant(_) => "v",
            Value::Dict(_) => "a{sv}",
        }
    }
}

#[derive(Default)]
struct Out(Vec<u8>);

impl Out {
    fn align(&mut self, n: usize) {
        self.0.resize(self.0.len().next_multiple_of(n), 0);
    }

    fn u32(&mut self, v: u32) {
        self.align(4);
        self.0.extend_from_slice(&v.to_le_bytes());
    }

    fn string(&mut self, v: &str) {
        self.u32(v.len() as u32);
        self.0.extend_from_slice(v.as_bytes());
        self.0.push(0);
    }

    fn signature(&mut self, v: &str) {
        self.0.push(v.len() as u8);
        self.0.extend_from_slice(v.as_bytes());
        self.0.push(0);
    }

    /// An array: its length in bytes does not count the padding before the first element.
    fn array(&mut self, element: usize, items: impl FnOnce(&mut Out)) {
        self.u32(0);
        let at = self.0.len() - 4;
        self.align(element);
        let start = self.0.len();
        items(self);
        let length = (self.0.len() - start) as u32;
        self.0[at..at + 4].copy_from_slice(&length.to_le_bytes());
    }

    fn value(&mut self, value: &Value) {
        match value {
            Value::U32(v) => self.u32(*v),
            Value::Double(v) => {
                self.align(8);
                self.0.extend_from_slice(&v.to_le_bytes());
            }
            Value::Str(v) | Value::Path(v) => self.string(v),
            Value::Doubles(list) => self.array(8, |o| {
                for v in list {
                    o.0.extend_from_slice(&v.to_le_bytes());
                }
            }),
            Value::Strs(list) | Value::Paths(list) => {
                self.array(4, |o| list.iter().for_each(|v| o.string(v)));
            }
            Value::Variant(v) => {
                self.signature(v.signature());
                self.value(v);
            }
            Value::Dict(entries) => self.array(8, |o| {
                for (key, v) in entries {
                    o.align(8);
                    o.string(key);
                    o.signature(v.signature());
                    o.value(v);
                }
            }),
        }
    }
}

struct In<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> In<'a> {
    fn align(&mut self, n: usize) {
        self.at = self.at.next_multiple_of(n);
    }

    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let v = self.data.get(self.at..self.at.checked_add(n)?)?;
        self.at += n;
        Some(v)
    }

    fn u32(&mut self) -> Option<u32> {
        self.align(4);
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    fn double(&mut self) -> Option<f64> {
        self.align(8);
        Some(f64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }

    fn text(&mut self, n: usize) -> Option<String> {
        let v = String::from_utf8_lossy(self.take(n)?).into_owned();
        self.take(1)?;
        Some(v)
    }

    fn string(&mut self) -> Option<String> {
        let n = self.u32()? as usize;
        self.text(n)
    }

    fn signature(&mut self) -> Option<String> {
        let n = self.take(1)?[0] as usize;
        self.text(n)
    }

    fn array<T>(
        &mut self,
        element: usize,
        item: impl Fn(&mut In<'a>) -> Option<T>,
    ) -> Option<Vec<T>> {
        let length = self.u32()? as usize;
        self.align(element);
        let end = self.at.checked_add(length)?;
        let mut list = Vec::new();
        while self.at < end {
            list.push(item(self)?);
        }
        Some(list)
    }
}

/// What a call is about.
#[derive(Default)]
struct Call {
    kind: u8,
    flags: u8,
    serial: u32,
    path: String,
    interface: String,
    member: String,
    signature: String,
    /// Who a message of a bus is from.
    sender: String,
}

/// A message at the start of `data`: it and the bytes it takes; `None` while incomplete.
fn parse(data: &[u8]) -> Option<(Call, Vec<u8>, usize)> {
    let mut r = In { data, at: 0 };
    let fixed = r.take(4)?;
    let mut call = Call {
        kind: fixed[1],
        flags: fixed[2],
        ..Call::default()
    };
    let length = r.u32()? as usize;
    call.serial = r.u32()?;
    let fields = r.u32()? as usize;
    let end = r.at.checked_add(fields)?;
    while r.at < end {
        r.align(8);
        let code = r.take(1)?[0];
        let kind = r.signature()?;
        let text = match kind.as_str() {
            "s" | "o" => r.string()?,
            "g" => r.signature()?,
            "u" => r.u32()?.to_string(),
            _ => return None,
        };
        match code {
            1 => call.path = text,
            2 => call.interface = text,
            3 => call.member = text,
            7 => call.sender = text,
            8 => call.signature = text,
            _ => {}
        }
    }
    r.align(8);
    let body = r.take(length)?.to_vec();
    Some((call, body, r.at))
}

/// A whole message.
fn message(
    kind: u8,
    serial: u32,
    fields: &[(u8, Value)],
    reply_to: Option<u32>,
    body: &[Value],
) -> Vec<u8> {
    let mut content = Out::default();
    let mut signature = String::new();
    for v in body {
        signature.push_str(v.signature());
        content.value(v);
    }
    let mut m = Out(vec![b'l', kind, NO_REPLY_EXPECTED, 1]);
    m.u32(content.0.len() as u32);
    m.u32(serial);
    m.array(8, |o| {
        for (code, v) in fields {
            o.align(8);
            o.0.push(*code);
            o.signature(v.signature());
            o.value(v);
        }
        if let Some(to) = reply_to {
            o.align(8);
            o.0.push(5);
            o.signature("u");
            o.u32(to);
        }
        if !signature.is_empty() {
            o.align(8);
            o.0.push(8);
            o.signature("g");
            o.signature(&signature);
        }
    });
    m.align(8);
    m.0.extend(content.0);
    m.0
}

type Answer = Result<Vec<Value>, (&'static str, &'static str)>;
const UNKNOWN_METHOD: (&str, &str) = ("org.freedesktop.DBus.Error.UnknownMethod", "no such method");
const INVALID_ARGS: (&str, &str) = (
    "org.freedesktop.DBus.Error.InvalidArgs",
    "invalid arguments",
);
const NO_PROPERTY: (&str, &str) = (
    "org.PulseAudio.Core1.NoSuchPropertyError",
    "no such property",
);

/// The XML that tells `dbus-python` the types of the arguments.
fn introspection(path: &str) -> String {
    let method = |name: &str, arguments: &[(&str, &str)]| {
        let arguments: String = arguments
            .iter()
            .map(|(kind, way)| format!("<arg type=\"{kind}\" direction=\"{way}\"/>"))
            .collect();
        format!("<method name=\"{name}\">{arguments}</method>")
    };
    let interface = |name: &str, methods: &[String]| {
        format!(
            "<interface name=\"{name}\">{}</interface>",
            methods.concat()
        )
    };
    let properties = interface(
        PROPERTIES,
        &[
            method("Get", &[("s", "in"), ("s", "in"), ("v", "out")]),
            method("GetAll", &[("s", "in"), ("a{sv}", "out")]),
        ],
    );
    let own = if path == LOOKUP {
        format!(
            "<interface name=\"{LOOKUP_IFACE}\">\
             <property name=\"Address\" type=\"s\" access=\"read\"/></interface>"
        )
    } else if path == MANAGER {
        interface(MANAGER_IFACE, &[method("RemoveProfile", &[("s", "in")])])
    } else if path == CORE {
        interface(
            CORE_IFACE,
            &[
                method("ListenForSignal", &[("s", "in"), ("ao", "in")]),
                method("StopListeningForSignal", &[("s", "in")]),
            ],
        )
    } else {
        interface(
            EQUALIZER_IFACE,
            &[
                method(
                    "FilterAtPoints",
                    &[("u", "in"), ("au", "in"), ("ad", "out"), ("d", "out")],
                ),
                method(
                    "SeedFilter",
                    &[("u", "in"), ("au", "in"), ("ad", "in"), ("d", "in")],
                ),
                method("SaveProfile", &[("u", "in"), ("s", "in")]),
                method("LoadProfile", &[("u", "in"), ("s", "in")]),
                method("SaveState", &[]),
                method("GetFilter", &[("u", "in"), ("ad", "out"), ("d", "out")]),
                method("SetFilter", &[("u", "in"), ("ad", "in"), ("d", "in")]),
            ],
        )
    };
    format!("<node>{properties}{own}</node>")
}

fn sink_path(index: u32) -> String {
    format!("{CORE}/sink{index}")
}

/// The profiles saved, one a line: name, preamp and the gains.
pub fn saved_profiles() -> BTreeMap<String, Curve> {
    let mut profiles = BTreeMap::new();
    let Ok(fd) = u64::try_from(files::open_at(AT_FDCWD, PROFILES_FILE, 0, 0)) else {
        return profiles;
    };
    let mut text = Vec::new();
    let mut chunk = vec![0; 65536];
    loop {
        let n = files::read(fd, &mut chunk);
        if n <= 0 {
            break;
        }
        text.extend_from_slice(&chunk[..n as usize]);
    }
    files::close(fd);
    for line in String::from_utf8_lossy(&text).lines() {
        let mut parts = line.split('\t');
        let (Some(name), Some(preamp)) = (parts.next(), parts.next()) else {
            continue;
        };
        let (Ok(preamp), Ok(gains)) = (
            preamp.parse(),
            parts.map(str::parse).collect::<Result<Vec<f64>, _>>(),
        ) else {
            continue;
        };
        profiles.insert(name.to_string(), Curve { gains, preamp });
    }
    profiles
}

fn save_profiles(profiles: &BTreeMap<String, Curve>) {
    let mut text = String::new();
    for (name, curve) in profiles {
        text.push_str(&format!("{name}\t{}", curve.preamp));
        for g in &curve.gains {
            text.push_str(&format!("\t{g}"));
        }
        text.push('\n');
    }
    for (at, _) in PROFILES_FILE.match_indices('/').skip(1) {
        let _ = files::ops::mkdir(AT_FDCWD, &PROFILES_FILE[..at], 0o700);
    }
    // Write, create, truncate.
    let fd = files::open_at(AT_FDCWD, PROFILES_FILE, 0o1101, 0o600);
    if let Ok(fd) = u64::try_from(fd) {
        let mut data = text.as_bytes();
        while !data.is_empty() {
            let n = files::write(fd, data);
            if n <= 0 {
                break;
            }
            data = &data[n as usize..];
        }
        files::close(fd);
    }
}

impl Peer {
    pub fn new(fd: u64) -> Peer {
        Peer {
            fd,
            input: Vec::new(),
            output: Vec::new(),
            begun: false,
            bus: false,
            signals: Vec::new(),
            serial: 0,
        }
    }

    fn next_serial(&mut self) -> u32 {
        self.serial += 1;
        self.serial
    }

    /// The lines of the authentication: whoever can open the socket is let in.
    fn authenticate(&mut self) -> Option<()> {
        // The connection starts with a NUL.
        if self.input.first() == Some(&0) {
            self.input.remove(0);
        }
        while !self.begun {
            let Some(end) = self.input.windows(2).position(|w| w == b"\r\n") else {
                break;
            };
            let line = String::from_utf8_lossy(&self.input[..end]).into_owned();
            self.input.drain(..end + 2);
            let words: Vec<&str> = line.split_whitespace().collect();
            let ok = "OK 656c666f656c666f656c666f656c666f\r\n";
            let reply = match words.as_slice() {
                ["BEGIN"] => {
                    self.begun = true;
                    continue;
                }
                ["AUTH", "EXTERNAL" | "ANONYMOUS", _] => ok,
                ["AUTH", "EXTERNAL"] => "DATA\r\n",
                ["DATA", ..] => ok,
                ["AUTH", ..] => "REJECTED EXTERNAL ANONYMOUS\r\n",
                _ => "ERROR\r\n",
            };
            self.output.extend_from_slice(reply.as_bytes());
        }
        (self.input.len() <= MAX_MESSAGE).then_some(())
    }
}

/// A socket connected to the address of a bus, `unix:path=` or `unix:abstract=`.
fn dial(address: &str) -> Option<u64> {
    let mut name = (AF_UNIX as u16).to_le_bytes().to_vec();
    let (kind, rest) = address.split(';').next()?.split_once(':')?;
    if kind != "unix" {
        return None;
    }
    let value = |key| rest.split(',').find_map(|p| p.strip_prefix(key));
    if let Some(path) = value("path=") {
        name.extend_from_slice(path.as_bytes());
        name.push(0);
    } else {
        name.push(0);
        name.extend_from_slice(value("abstract=")?.as_bytes());
    }
    let fd = network::socket(AF_UNIX, SOCK_STREAM | SOCK_NONBLOCK | SOCK_CLOEXEC, 0);
    let fd = u64::try_from(fd).ok()?;
    if network::connect(fd, name.as_ptr() as u64, name.len() as u64) != 0 {
        files::close(fd);
        return None;
    }
    Some(fd)
}

/// The next line the bus sends while it lets us in.
fn line(fd: u64) -> Option<String> {
    let mut line = Vec::new();
    while !line.ends_with(b"\r\n") && line.len() < 512 {
        let mut entry = [0u8; 8];
        entry[..4].copy_from_slice(&(fd as i32).to_le_bytes());
        entry[4..6].copy_from_slice(&POLLIN.to_le_bytes());
        // The bus is of this machine: one that says nothing for this long is not there.
        wait::poll(entry.as_mut_ptr() as u64, 1, 2000);
        let mut byte = [0; 1];
        if files::read(fd, &mut byte) != 1 {
            return None;
        }
        line.push(byte[0]);
    }
    String::from_utf8(line).ok()
}

/// A peer of the bus at `address`, which holds the name of the daemon there.
fn register(address: &str) -> Option<Peer> {
    let fd = dial(address)?;
    let joined = (|| {
        // Who we are is in the credentials of the socket.
        files::write(fd, b"\0AUTH EXTERNAL\r\n");
        line(fd)?.starts_with("DATA").then_some(())?;
        files::write(fd, b"DATA\r\n");
        line(fd)?.starts_with("OK").then_some(())?;
        files::write(fd, b"BEGIN\r\n");
        Some(())
    })();
    if joined.is_none() {
        files::close(fd);
        return None;
    }
    let mut peer = Peer::new(fd);
    peer.begun = true;
    peer.bus = true;
    // Do not wait in line for a name another daemon has.
    let calls: [(&str, &[Value]); 2] = [
        ("Hello", &[]),
        ("RequestName", &[Value::Str(BUS_NAME.into()), Value::U32(4)]),
    ];
    for (member, body) in calls {
        let fields = [
            (1, Value::Path("/org/freedesktop/DBus".into())),
            (2, Value::Str("org.freedesktop.DBus".into())),
            (3, Value::Str(member.into())),
            (6, Value::Str("org.freedesktop.DBus".into())),
        ];
        let serial = peer.next_serial();
        let mut m = message(METHOD_CALL, serial, &fields, None, body);
        // It is answered.
        m[2] = 0;
        peer.output.extend(m);
    }
    Some(peer)
}

/// The value of a variable in the environment of a process.
fn variable(pid: &str, name: &str) -> Option<String> {
    let path = format!("/proc/{pid}/environ");
    let fd = u64::try_from(files::open_at(AT_FDCWD, &path, 0, 0)).ok()?;
    let mut environment = vec![0; 1 << 16];
    let n = files::read(fd, &mut environment);
    files::close(fd);
    environment[..usize::try_from(n).ok()?]
        .split(|&b| b == 0)
        .find_map(|v| {
            let v = std::str::from_utf8(v).ok()?;
            Some(v.strip_prefix(name)?.strip_prefix('=')?.to_string())
        })
}

impl Server {
    /// Takes the name of the daemon on the session bus its clients use, if there is one.
    pub(super) fn join_session_bus(&mut self) {
        if self.dbus_modules.is_empty() || self.peers.iter().any(|p| p.bus) {
            return;
        }
        // The daemon is the container's: it learns of the bus from the programs that talk to it.
        let processes: Vec<String> = self
            .clients
            .iter()
            .flatten()
            .rev()
            .filter_map(|c| {
                let (_, v) = c
                    .proplist
                    .iter()
                    .find(|p| p.0 == "application.process.id")?;
                let v = String::from_utf8_lossy(v);
                Some(v.trim_end_matches('\0').to_string())
            })
            .collect();
        let addresses = processes
            .iter()
            .filter_map(|p| {
                variable(p, "DBUS_SESSION_BUS_ADDRESS")
                    .or_else(|| Some(format!("unix:path={}/bus", variable(p, "XDG_RUNTIME_DIR")?)))
            })
            .chain(["unix:path=/run/user/0/bus".to_string()]);
        for address in addresses {
            if let Some(peer) = register(&address) {
                self.peers.push(peer);
                return;
            }
        }
    }

    /// The sinks of `module-equalizer-sink`, each with the link that has its filter.
    fn equalized(&self) -> Vec<u32> {
        self.sinks
            .keys()
            .copied()
            .filter(|&s| self.equalizer(s).is_some())
            .collect()
    }

    fn property(&self, path: &str, interface: &str, name: &str) -> Option<Value> {
        let sink = path
            .strip_prefix(&format!("{CORE}/sink"))
            .and_then(|n| n.parse::<u32>().ok());
        Some(match (interface, name) {
            (LOOKUP_IFACE, "Address") if path == LOOKUP => {
                Value::Str(format!("unix:path={SOCKET}"))
            }
            (MANAGER_IFACE, "InterfaceRevision") if path == MANAGER => Value::U32(1),
            (MANAGER_IFACE, "EqualizedSinks") if path == MANAGER => {
                Value::Paths(self.equalized().into_iter().map(sink_path).collect())
            }
            (MANAGER_IFACE, "Profiles") if path == MANAGER => {
                Value::Strs(self.profiles.keys().cloned().collect())
            }
            (CORE_IFACE, "Sinks") if path == CORE => {
                Value::Paths(self.sinks.keys().copied().map(sink_path).collect())
            }
            (DEVICE_IFACE, "Name") => Value::Str(self.sinks.get(&sink?)?.name.clone()),
            (DEVICE_IFACE, "Index") => {
                self.sinks.get(&sink?)?;
                Value::U32(sink?)
            }
            (EQUALIZER_IFACE, name) => {
                let e = self.equalizer(sink?)?;
                match name {
                    "InterfaceRevision" => Value::U32(1),
                    "SampleRate" => Value::U32(e.rate),
                    "FilterSampleRate" => Value::U32(Equalizer::bins_at(e.rate) as u32),
                    "NChannels" => Value::U32(e.channels() as u32),
                    _ => return None,
                }
            }
            _ => return None,
        })
    }

    fn answer_dbus(&mut self, peer: &mut Peer, call: &Call, body: &[u8]) -> Answer {
        let mut r = In { data: body, at: 0 };
        let sink = call
            .path
            .strip_prefix(&format!("{CORE}/sink"))
            .and_then(|n| n.parse::<u32>().ok());
        let none = Ok(Vec::new());
        match call.member.as_str() {
            "Hello" => return Ok(vec![Value::Str(":1.0".into())]),
            "Introspect" => return Ok(vec![Value::Str(introspection(&call.path))]),
            "Ping" => return none,
            "Get" | "GetAll" => {
                let interface = r.string().ok_or(INVALID_ARGS)?;
                if call.member == "Get" {
                    let name = r.string().ok_or(INVALID_ARGS)?;
                    let value = self.property(&call.path, &interface, &name);
                    return Ok(vec![Value::Variant(Box::new(value.ok_or(NO_PROPERTY)?))]);
                }
                let entries = [
                    "Address",
                    "InterfaceRevision",
                    "EqualizedSinks",
                    "Profiles",
                    "Sinks",
                    "Name",
                    "Index",
                    "SampleRate",
                    "FilterSampleRate",
                    "NChannels",
                ]
                .iter()
                .filter_map(|n| {
                    let v = self.property(&call.path, &interface, n)?;
                    Some((n.to_string(), v))
                })
                .collect();
                return Ok(vec![Value::Dict(entries)]);
            }
            "ListenForSignal" if call.path == CORE => {
                let name = r.string().ok_or(INVALID_ARGS)?;
                peer.signals.push(name);
                return none;
            }
            "StopListeningForSignal" if call.path == CORE => {
                let name = r.string().ok_or(INVALID_ARGS)?;
                peer.signals.retain(|s| *s != name);
                return none;
            }
            "RemoveProfile" if call.path == MANAGER => {
                let name = r.string().ok_or(INVALID_ARGS)?;
                self.profiles.remove(&name).ok_or(INVALID_ARGS)?;
                save_profiles(&self.profiles);
                self.emit(MANAGER, MANAGER_IFACE, "ProfilesChanged", None);
                return none;
            }
            _ => {}
        }
        let sink = sink.ok_or(UNKNOWN_METHOD)?;
        let e = self.equalizer(sink).ok_or(UNKNOWN_METHOD)?;
        let bins = Equalizer::bins_at(e.rate);
        let changed = match call.member.as_str() {
            "SaveState" => return none,
            "GetFilter" => {
                let curve = e.curve(r.u32().ok_or(INVALID_ARGS)?).ok_or(INVALID_ARGS)?;
                return Ok(vec![
                    Value::Doubles(curve.gains.clone()),
                    Value::Double(curve.preamp),
                ]);
            }
            "FilterAtPoints" => {
                let channel = r.u32().ok_or(INVALID_ARGS)?;
                let curve = e.curve(channel).ok_or(INVALID_ARGS)?;
                let xs = r.array(4, In::u32).ok_or(INVALID_ARGS)?;
                let ys = xs
                    .iter()
                    .map(|&x| curve.gains.get(x as usize).copied())
                    .collect::<Option<Vec<f64>>>()
                    .ok_or(INVALID_ARGS)?;
                return Ok(vec![Value::Doubles(ys), Value::Double(curve.preamp)]);
            }
            "SaveProfile" => {
                let channel = r.u32().ok_or(INVALID_ARGS)?;
                let name = r.string().ok_or(INVALID_ARGS)?;
                if name.contains(['\t', '\n']) {
                    return Err(INVALID_ARGS);
                }
                let curve = e.curve(channel).ok_or(INVALID_ARGS)?.clone();
                self.profiles.insert(name, curve);
                save_profiles(&self.profiles);
                self.emit(MANAGER, MANAGER_IFACE, "ProfilesChanged", None);
                return none;
            }
            "SeedFilter" => {
                let channel = r.u32().ok_or(INVALID_ARGS)?;
                let xs = r.array(4, In::u32).ok_or(INVALID_ARGS)?;
                let ys = r.array(8, In::double).ok_or(INVALID_ARGS)?;
                let preamp = r.double().ok_or(INVALID_ARGS)?;
                let curve = Curve::seeded(bins, &xs, &ys, preamp).ok_or(INVALID_ARGS)?;
                (channel, curve)
            }
            "SetFilter" => {
                let channel = r.u32().ok_or(INVALID_ARGS)?;
                let gains = r.array(8, In::double).ok_or(INVALID_ARGS)?;
                let preamp = r.double().ok_or(INVALID_ARGS)?;
                (channel, Curve { gains, preamp })
            }
            "LoadProfile" => {
                let channel = r.u32().ok_or(INVALID_ARGS)?;
                let name = r.string().ok_or(INVALID_ARGS)?;
                let curve = self.profiles.get(&name).ok_or(INVALID_ARGS)?.clone();
                (channel, curve)
            }
            _ => return Err(UNKNOWN_METHOD),
        };
        let e = self.equalizer_mut(sink).ok_or(UNKNOWN_METHOD)?;
        if !e.set(changed.0, &changed.1) {
            return Err(INVALID_ARGS);
        }
        self.emit(&sink_path(sink), EQUALIZER_IFACE, "FilterChanged", None);
        none
    }

    /// A sink of the equalizer came or went.
    pub(super) fn equalizer_signal(&mut self, member: &str, sink: u32) {
        self.emit(MANAGER, MANAGER_IFACE, member, Some(sink_path(sink)));
    }

    /// Sends a signal to the peers that listen for it.
    fn emit(&mut self, path: &str, interface: &str, member: &str, about: Option<String>) {
        let full = format!("{interface}.{member}");
        for peer in &mut self.peers {
            if peer.signals.iter().any(|s| s.is_empty() || *s == full) {
                let serial = peer.next_serial();
                let fields = [
                    (1, Value::Path(path.into())),
                    (2, Value::Str(interface.into())),
                    (3, Value::Str(member.into())),
                ];
                let body: Vec<Value> = about.iter().cloned().map(Value::Path).collect();
                let m = message(SIGNAL, serial, &fields, None, &body);
                peer.output.extend(m);
            }
        }
    }

    /// Takes what a D-Bus peer sent and answers it; drops it when it ends.
    pub(super) fn serve_peer(&mut self, at: usize) {
        let mut peer = self.peers.swap_remove(at);
        if self.serve(&mut peer).is_some() {
            self.peers.push(peer);
        } else {
            files::close(peer.fd);
        }
    }

    fn serve(&mut self, peer: &mut Peer) -> Option<()> {
        let mut chunk = vec![0; 65536];
        let n = files::read(peer.fd, &mut chunk);
        if n == 0 || (n < 0 && n != -EAGAIN) {
            return None;
        }
        peer.input.extend_from_slice(&chunk[..n.max(0) as usize]);
        if !peer.begun {
            peer.authenticate()?;
            if !peer.begun {
                return Some(());
            }
        }
        while let Some((call, body, length)) = parse(&peer.input) {
            peer.input.drain(..length);
            if call.kind != METHOD_CALL {
                continue;
            }
            let answer = self.answer_dbus(peer, &call, &body);
            if call.flags & NO_REPLY_EXPECTED != 0 {
                continue;
            }
            let serial = peer.next_serial();
            // A bus takes the answer to who asked.
            let to: Vec<(u8, Value)> = (!call.sender.is_empty())
                .then(|| (6, Value::Str(call.sender.clone())))
                .into_iter()
                .collect();
            let m = match answer {
                Ok(values) => message(METHOD_RETURN, serial, &to, Some(call.serial), &values),
                Err((name, text)) => message(
                    ERROR_MESSAGE,
                    serial,
                    &to.into_iter()
                        .chain([(4, Value::Str(name.into()))])
                        .collect::<Vec<_>>(),
                    Some(call.serial),
                    &[Value::Str(text.into())],
                ),
            };
            peer.output.extend(m);
        }
        (peer.input.len() <= MAX_MESSAGE).then_some(())
    }

    /// Writes what waits for the D-Bus peers.
    pub(super) fn flush_peers(&mut self) {
        for peer in &mut self.peers {
            while !peer.output.is_empty() {
                let n = files::write(peer.fd, &peer.output);
                if n <= 0 {
                    break;
                }
                peer.output.drain(..n as usize);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_is_read_as_it_was_written() {
        let fields = [
            (1, Value::Path("/a".into())),
            (3, Value::Str("Ping".into())),
        ];
        let body = [Value::U32(7), Value::Doubles(vec![0.5])];
        let m = message(METHOD_CALL, 9, &fields, None, &body);
        let (call, body, length) = parse(&m).unwrap();
        assert_eq!((call.serial, length), (9, m.len()));
        assert_eq!(
            (&*call.path, &*call.member, &*call.signature),
            ("/a", "Ping", "uad")
        );
        let mut r = In { data: &body, at: 0 };
        assert_eq!(r.u32(), Some(7));
        assert_eq!(r.array(8, In::double), Some(vec![0.5]));
        assert!(parse(&m[..m.len() - 1]).is_none());
    }
}
