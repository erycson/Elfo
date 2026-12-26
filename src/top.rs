//! `top`: the processes of a container as `ps` shows them. The daemon runs the `ps` of its
//! machine; here the container says what its processes are (see [`facts`]) and this writes the
//! columns that the options of `ps` ask for.

use serde_json::{Value, json};
use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::Storage::FileSystem::FileTimeToLocalFileTime;

const TICKS: u64 = 100;
const PAGE_KB: u64 = 4;
const DAY: i64 = 86_400;

/// What the container says of each of its processes, in the order of their numbers in it.
pub fn facts() -> Value {
    use crate::procfs::{Entry, lookup};
    let mut ids: Vec<(u32, u32)> = crate::tree::pids()
        .into_iter()
        .map(|real| (crate::tree::virt(real), real))
        .chain(crate::tree::zombies().iter().map(|z| (z.pid, z.real)))
        .filter(|&(pid, _)| pid != 0)
        .collect();
    ids.sort_unstable();
    ids.dedup();
    let list = ids.into_iter().filter_map(|(pid, real)| {
        let read = |name: &str| match lookup(&format!("/proc/{pid}/{name}"))? {
            Entry::File(data) => Some(String::from_utf8_lossy(&data).into_owned()),
            _ => None,
        };
        // One that ended meanwhile is left out.
        let stat = read("stat")?;
        let uid = read("status").and_then(|s| {
            let line = s.lines().find_map(|l| l.strip_prefix("Uid:"))?.to_string();
            line.split_whitespace().nth(1)?.parse::<u32>().ok()
        });
        let parent = crate::tree::parent(real).or_else(|| match crate::tree::ppid(real) {
            0 => None,
            p => crate::tree::real(p),
        });
        Some(json!({
            "pid": real,
            "ppid": parent,
            "uid": uid.unwrap_or(0),
            "stat": stat,
            "args": read("cmdline").unwrap_or_default(),
        }))
    });
    Value::Array(list.collect())
}

/// A process, with its times in seconds.
struct Process {
    pid: u64,
    ppid: u64,
    uid: u64,
    comm: String,
    args: String,
    state: String,
    pgrp: i64,
    session: i64,
    tty: i64,
    tpgid: i64,
    cpu: u64,
    age: u64,
    nice: String,
    priority: String,
    threads: u64,
    vsz_kb: u64,
    rss_kb: u64,
    leader: bool,
}

impl Process {
    /// `outer` is the parent of those whose own is not in the container; `up` how long the machine
    /// has been.
    fn of(v: &Value, outer: u64, up: u64) -> Option<Self> {
        let stat = v["stat"].as_str()?;
        let (open, close) = (stat.find('(')?, stat.rfind(')')?);
        let f: Vec<&str> = stat[close + 1..].split_whitespace().collect();
        // `n` as in proc(5), where the state is the third.
        let field = |n: usize| f.get(n - 3).copied().unwrap_or("0");
        let number = |n: usize| field(n).parse::<i64>().unwrap_or(0);
        let positive = |n: usize| number(n).max(0) as u64;
        let args: Vec<&str> = (v["args"].as_str()?.trim_end_matches('\0').split('\0')).collect();
        Some(Self {
            pid: v["pid"].as_u64()?,
            ppid: v["ppid"].as_u64().unwrap_or(outer),
            uid: v["uid"].as_u64()?,
            comm: stat[open + 1..close].to_string(),
            args: args.join(" "),
            state: field(3).to_string(),
            pgrp: number(5),
            session: number(6),
            tty: number(7),
            tpgid: number(8),
            cpu: (positive(14) + positive(15)) / TICKS,
            age: up.saturating_sub(positive(22) / TICKS),
            priority: (39 - number(18)).to_string(),
            nice: field(19).to_string(),
            threads: positive(20),
            vsz_kb: positive(23) / 1024,
            rss_kb: number(24).max(0) as u64 * PAGE_KB,
            leader: stat[..open].trim() == field(6),
        })
    }

    fn command(&self, whole: bool) -> String {
        let dead = if self.state == "Z" { " <defunct>" } else { "" };
        match (whole, self.args.is_empty()) {
            (true, false) => self.args.clone(),
            (true, true) => format!("[{}]{dead}", self.comm),
            _ => format!("{}{dead}", self.comm),
        }
    }

    fn terminal(&self) -> String {
        match (self.tty >> 8, self.tty & 0xff) {
            (136, n) => format!("pts/{n}"),
            _ => "?".into(),
        }
    }

    fn user(&self) -> String {
        match self.uid {
            0 => "root".into(),
            n => n.to_string(),
        }
    }

    /// The processor time of its whole life, in tenths of a percent.
    fn share(&self) -> u64 {
        (self.cpu * 1000).checked_div(self.age).unwrap_or(0)
    }
}

/// What the machine is and what time it is, for all the processes of an answer.
struct Machine {
    now: i64,
    memory_kb: u64,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Column {
    Pid,
    Ppid,
    Pgid,
    Sid,
    Uid,
    User,
    Name,
    Args,
    Cpu,
    WholeCpu,
    Memory,
    Vsz,
    Rss,
    Tty,
    Stat,
    State,
    Start,
    BsdStart,
    Time,
    BsdTime,
    Elapsed,
    Nice,
    Priority,
    Threads,
}

/// The columns of `-o`, with the titles `ps` gives them.
const NAMED: [(&str, &str, Column); 41] = [
    ("pid", "PID", Column::Pid),
    ("tgid", "TGID", Column::Pid),
    ("ppid", "PPID", Column::Ppid),
    ("pgid", "PGID", Column::Pgid),
    ("pgrp", "PGRP", Column::Pgid),
    ("sid", "SID", Column::Sid),
    ("sess", "SESS", Column::Sid),
    ("session", "SESS", Column::Sid),
    ("uid", "UID", Column::Uid),
    ("euid", "EUID", Column::Uid),
    ("user", "USER", Column::User),
    ("uname", "USER", Column::User),
    ("euser", "EUSER", Column::User),
    ("comm", "COMMAND", Column::Name),
    ("ucmd", "CMD", Column::Name),
    ("ucomm", "COMMAND", Column::Name),
    ("cmd", "CMD", Column::Args),
    ("args", "COMMAND", Column::Args),
    ("command", "COMMAND", Column::Args),
    ("pcpu", "%CPU", Column::Cpu),
    ("%cpu", "%CPU", Column::Cpu),
    ("c", "C", Column::WholeCpu),
    ("pmem", "%MEM", Column::Memory),
    ("%mem", "%MEM", Column::Memory),
    ("vsz", "VSZ", Column::Vsz),
    ("vsize", "VSZ", Column::Vsz),
    ("rss", "RSS", Column::Rss),
    ("rssize", "RSS", Column::Rss),
    ("tty", "TT", Column::Tty),
    ("tt", "TT", Column::Tty),
    ("tname", "TTY", Column::Tty),
    ("stat", "STAT", Column::Stat),
    ("state", "S", Column::State),
    ("s", "S", Column::State),
    ("stime", "STIME", Column::Start),
    ("start_time", "START", Column::Start),
    ("time", "TIME", Column::Time),
    ("cputime", "TIME", Column::Time),
    ("etime", "ELAPSED", Column::Elapsed),
    ("ni", "NI", Column::Nice),
    ("pri", "PRI", Column::Priority),
];
const THREADS: (&str, &str, Column) = ("nlwp", "NLWP", Column::Threads);

type Columns = Vec<(String, Column)>;

fn titled(list: &[(&str, Column)]) -> Columns {
    list.iter().map(|&(t, c)| (t.to_string(), c)).collect()
}

/// The columns the options of `ps` ask for; the processes are always those of the container.
fn columns(options: &str) -> Result<Columns, String> {
    const FULL: [(&str, Column); 8] = [
        ("UID", Column::User),
        ("PID", Column::Pid),
        ("PPID", Column::Ppid),
        ("C", Column::WholeCpu),
        ("STIME", Column::Start),
        ("TTY", Column::Tty),
        ("TIME", Column::Time),
        ("CMD", Column::Args),
    ];
    const SHORT: [(&str, Column); 4] = [
        ("PID", Column::Pid),
        ("TTY", Column::Tty),
        ("TIME", Column::Time),
        ("CMD", Column::Name),
    ];
    const OF_USERS: [(&str, Column); 11] = [
        ("USER", Column::User),
        ("PID", Column::Pid),
        ("%CPU", Column::Cpu),
        ("%MEM", Column::Memory),
        ("VSZ", Column::Vsz),
        ("RSS", Column::Rss),
        ("TTY", Column::Tty),
        ("STAT", Column::Stat),
        ("START", Column::BsdStart),
        ("TIME", Column::BsdTime),
        ("COMMAND", Column::Args),
    ];
    const BSD: [(&str, Column); 5] = [
        ("PID", Column::Pid),
        ("TTY", Column::Tty),
        ("STAT", Column::Stat),
        ("TIME", Column::BsdTime),
        ("COMMAND", Column::Args),
    ];
    let unsupported = |o: &str| Err(format!("ps: unsupported option: {o}"));
    let mut chosen = titled(&SHORT);
    let mut named: Columns = Vec::new();
    let mut words = options.split_whitespace();
    while let Some(word) = words.next() {
        let (bsd, letters) = match word.strip_prefix('-') {
            Some(l) => (false, l),
            None => (true, word),
        };
        if bsd && chosen == titled(&SHORT) {
            chosen = titled(&BSD);
        }
        for (i, letter) in letters.char_indices() {
            match (letter, bsd) {
                // Which processes, and how wide.
                ('e' | 'A' | 'a' | 'w', false) | ('a' | 'x' | 'w', true) => {}
                ('f', false) => chosen = titled(&FULL),
                ('u', true) => chosen = titled(&OF_USERS),
                ('o', _) => {
                    let glued = &letters[i + 1..];
                    let list = if glued.is_empty() {
                        words.next().ok_or("ps: list of formats after -o missing")?
                    } else {
                        glued
                    };
                    add_named(&mut named, list)?;
                    break;
                }
                _ => return unsupported(word),
            }
        }
    }
    let columns = if named.is_empty() { chosen } else { named };
    if columns.iter().any(|(t, _)| t == "PID") {
        Ok(columns)
    } else {
        Err("Couldn't find PID field in ps output".into())
    }
}

/// `pid,user=WHO`: a title takes the rest of the list.
fn add_named(to: &mut Columns, list: &str) -> Result<(), String> {
    let (names, title) = match list.split_once('=') {
        Some((names, title)) => (names, Some(title)),
        None => (list, None),
    };
    for name in names.split(',') {
        let (_, usual, column) = (NAMED.iter().chain([&THREADS]))
            .find(|(n, ..)| *n == name)
            .ok_or_else(|| {
                format!("ps: error: unknown user-defined format specifier \"{name}\"")
            })?;
        to.push(((*usual).to_string(), *column));
    }
    if let (Some(title), Some(last)) = (title, to.last_mut()) {
        // The daemon looks for the title, and lets no other column have it.
        if title.starts_with("PID") && last.1 != Column::Pid {
            let name = names.rsplit(',').next().unwrap_or(names);
            return Err(format!("specifying \"{name}={title}\" is not allowed"));
        }
        last.0 = title.to_string();
    }
    Ok(())
}

fn clock(seconds: u64, always_hours: bool) -> String {
    let (d, h, m, s) = (
        seconds / 86_400,
        seconds / 3600 % 24,
        seconds / 60 % 60,
        seconds % 60,
    );
    match (d, h) {
        (0, 0) if !always_hours => format!("{m:02}:{s:02}"),
        (0, _) => format!("{h:02}:{m:02}:{s:02}"),
        _ => format!("{d}-{h:02}:{m:02}:{s:02}"),
    }
}

/// When it began: the hour, or the day once that is another one.
fn began(p: &Process, now: i64, bsd: bool) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let at = now - p.age as i64;
    let (year, month, day) = crate::logdriver::civil(at.div_euclid(DAY));
    let recent = if bsd {
        now - at < DAY
    } else {
        at.div_euclid(DAY) == now.div_euclid(DAY)
    };
    if recent {
        let s = at.rem_euclid(DAY);
        format!("{:02}:{:02}", s / 3600, s / 60 % 60)
    } else if bsd || year == crate::logdriver::civil(now.div_euclid(DAY)).0 {
        format!("{}{day:02}", MONTHS[month as usize - 1])
    } else {
        year.to_string()
    }
}

fn cell(p: &Process, column: Column, m: &Machine) -> String {
    let tenths = |t: u64| format!("{}.{}", t / 10, t % 10);
    match column {
        Column::Pid => p.pid.to_string(),
        Column::Ppid => p.ppid.to_string(),
        Column::Pgid => p.pgrp.to_string(),
        Column::Sid => p.session.to_string(),
        Column::Uid => p.uid.to_string(),
        Column::User => p.user(),
        Column::Name => p.command(false),
        Column::Args => p.command(true),
        Column::Cpu => tenths(p.share()),
        Column::WholeCpu => (p.share() / 10).min(99).to_string(),
        Column::Memory => tenths((p.rss_kb * 1000).checked_div(m.memory_kb).unwrap_or(0)),
        Column::Vsz => p.vsz_kb.to_string(),
        Column::Rss => p.rss_kb.to_string(),
        Column::Tty => p.terminal(),
        Column::State => p.state.clone(),
        Column::Stat => {
            let nice: i64 = p.nice.parse().unwrap_or(0);
            let marks = [
                ("<", nice < 0),
                ("N", nice > 0),
                ("s", p.leader),
                ("l", p.threads > 1),
                ("+", p.tpgid > 0 && p.tpgid == p.pgrp),
            ];
            let on = marks.iter().filter(|(_, on)| *on).map(|(c, _)| *c);
            std::iter::once(p.state.as_str()).chain(on).collect()
        }
        Column::Start => began(p, m.now, false),
        Column::BsdStart => began(p, m.now, true),
        Column::Time => clock(p.cpu, true),
        Column::BsdTime => format!("{}:{:02}", p.cpu / 60, p.cpu % 60),
        Column::Elapsed => clock(p.age, false),
        Column::Nice => p.nice.clone(),
        Column::Priority => p.priority.clone(),
        Column::Threads => p.threads.to_string(),
    }
}

/// The seconds since 1970 on the clock of the wall.
fn local_now() -> i64 {
    const TO_1970: i64 = 11_644_473_600;
    let utc = crate::status::now() as i64;
    let t = ((utc + TO_1970) * 10_000_000) as u64;
    let from = FILETIME {
        dwLowDateTime: t as u32,
        dwHighDateTime: (t >> 32) as u32,
    };
    let mut to = from;
    // SAFETY: both are valid; on failure the time stays in UTC.
    unsafe { FileTimeToLocalFileTime(&from, &mut to) };
    let local = u64::from(to.dwHighDateTime) << 32 | u64::from(to.dwLowDateTime);
    (local / 10_000_000) as i64 - TO_1970
}

/// The titles, and a row for each process that `facts` tells of.
pub struct Table {
    pub titles: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

pub fn check(options: &str) -> Result<(), String> {
    columns(options).map(|_| ())
}

/// `outer`: the process that holds the container on Windows.
pub fn table(facts: &Value, options: &str, outer: u32) -> Result<Table, String> {
    // SAFETY: no preconditions.
    let up = unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() } / 1000;
    let machine = Machine {
        now: local_now(),
        memory_kb: crate::hostinfo::physical_memory() / 1024,
    };
    let columns = columns(options)?;
    let processes = facts.as_array().into_iter().flatten();
    let rows = processes
        .filter_map(|v| Process::of(v, outer.into(), up))
        .map(|p| {
            columns
                .iter()
                .map(|&(_, c)| cell(&p, c, &machine))
                .collect()
        })
        .collect();
    Ok(Table {
        titles: columns.into_iter().map(|(t, _)| t).collect(),
        rows,
    })
}

impl Table {
    /// As the client writes it: columns of 20 at least, three spaces apart.
    pub fn text(&self) -> String {
        let lines = || std::iter::once(&self.titles).chain(&self.rows);
        let last = self.titles.len().saturating_sub(1);
        let widths: Vec<usize> = (0..last)
            .map(|i| {
                let longest = lines().map(|l| l[i].chars().count()).max().unwrap_or(0);
                (longest + 3).max(20)
            })
            .collect();
        let mut out = String::new();
        for line in lines() {
            for (text, width) in line.iter().zip(&widths) {
                out.push_str(&format!("{text:<width$}"));
            }
            out.push_str(&line[last]);
            out.push('\n');
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn titles(options: &str) -> Result<String, String> {
        columns(options).map(|c| {
            let t: Vec<String> = c.into_iter().map(|(t, _)| t).collect();
            t.join(" ")
        })
    }

    #[test]
    fn the_options_of_ps_choose_the_columns() {
        let full = "UID PID PPID C STIME TTY TIME CMD";
        assert_eq!(titles("-ef").unwrap(), full);
        assert_eq!(titles("-e -f").unwrap(), full);
        assert_eq!(titles("-e").unwrap(), "PID TTY TIME CMD");
        assert_eq!(titles("ax").unwrap(), "PID TTY STAT TIME COMMAND");
        assert_eq!(
            titles("aux").unwrap(),
            "USER PID %CPU %MEM VSZ RSS TTY STAT START TIME COMMAND"
        );
        assert_eq!(titles("-eo pid,comm,user=WHO").unwrap(), "PID COMMAND WHO");
        assert_eq!(titles("-opid -o args").unwrap(), "PID COMMAND");
        assert_eq!(
            titles("-o comm").unwrap_err(),
            "Couldn't find PID field in ps output"
        );
        assert_eq!(
            titles("-o pid -o comm=PID").unwrap_err(),
            "specifying \"comm=PID\" is not allowed"
        );
        assert!(titles("-eo pid,nothing").is_err());
        assert!(titles("-Z").is_err());
    }

    #[test]
    fn a_process_is_written_as_ps_does() {
        let stat = "7 (a (b) c) S 1 7 7 34817 7 0 0 0 0 0 6000 500 0 0 20 0 3 0 100 8192 5 0";
        let v =
            json!({"pid": 4242, "ppid": null, "uid": 1000, "stat": stat, "args": "a\0-x\0y z\0"});
        let p = Process::of(&v, 99, 1000).expect("a process");
        let m = Machine {
            now: 20 * DAY + 600,
            memory_kb: 2000,
        };
        let show = |c| cell(&p, c, &m);
        assert_eq!(show(Column::Args), "a -x y z");
        assert_eq!(show(Column::Name), "a (b) c");
        assert_eq!(
            (show(Column::Pid), show(Column::Ppid)),
            ("4242".into(), "99".into())
        );
        assert_eq!(show(Column::Tty), "pts/1");
        assert_eq!(show(Column::Stat), "Ssl+");
        assert_eq!(show(Column::Time), "00:01:05");
        assert_eq!(show(Column::BsdTime), "1:05");
        assert_eq!(show(Column::Elapsed), "16:39");
        assert_eq!(show(Column::Cpu), "6.5");
        assert_eq!(show(Column::WholeCpu), "6");
        assert_eq!(
            (show(Column::Vsz), show(Column::Rss)),
            ("8".into(), "20".into())
        );
        assert_eq!(show(Column::Memory), "1.0");
        // Six minutes before midnight, yesterday.
        assert_eq!(show(Column::Start), "Jan20");
        assert_eq!(show(Column::BsdStart), "23:53");
        let v = json!({"pid": 1, "ppid": 2, "uid": 0, "stat": "9 (sh) Z 1 1 1 0 -1", "args": ""});
        let p = Process::of(&v, 99, 1000).expect("a process");
        assert_eq!(cell(&p, Column::Args, &m), "[sh] <defunct>");
        assert_eq!(cell(&p, Column::Tty, &m), "?");
    }
}
