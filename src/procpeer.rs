//! What of `/proc/<pid>` only the process itself can tell (its mappings, descriptors, counters and
//! namespaces): another process of the container asks it over a named pipe, and it answers with
//! the same code that serves `/proc/self`.

use crate::procfs::{self, Entry};
use crate::{files, peer, threads};
use std::cell::Cell;
use std::time::Duration;

/// How long one that does not answer is waited for.
const ANSWER: Duration = Duration::from_secs(2);

const NOTHING: u8 = 0;
const FILE: u8 = 1;
const DIR: u8 = 2;
const LINK: u8 = 3;

thread_local! {
    static SERVING: Cell<bool> = const { Cell::new(false) };
}

/// Whether this thread is answering another process, so that no guest thread is the current one.
pub fn serving() -> bool {
    SERVING.get()
}

/// Whether `rest`, the path below `/proc/<pid>`, is answered by the process itself.
pub fn asked(rest: &[&str]) -> bool {
    matches!(
        rest.first(),
        Some(
            &("auxv"
                | "fd"
                | "fdinfo"
                | "io"
                | "limits"
                | "maps"
                | "ns"
                | "personality"
                | "smaps"
                | "smaps_rollup"
                | "stat"
                | "statm"
                | "sched"
                | "status"
                | "oom_score")
        )
    )
}

/// Runs `f` on a thread of the loader that looks at the processes for somebody outside.
pub fn answering<T>(f: impl FnOnce() -> T) -> T {
    let before = SERVING.replace(true);
    let r = f();
    SERVING.set(before);
    r
}

fn pipe(pid: u32) -> String {
    format!("proc-{pid}")
}

fn encode(node: Option<Entry>) -> Vec<u8> {
    match node {
        None => vec![NOTHING],
        Some(Entry::File(data)) => [&[FILE][..], &data].concat(),
        Some(Entry::Dir(list)) => {
            let mut v = vec![DIR];
            for (name, kind) in list {
                v.extend_from_slice(name.as_bytes());
                v.extend([0, kind]);
            }
            v
        }
        Some(Entry::Link(target)) => [&[LINK][..], target.as_bytes()].concat(),
        // To another process a descriptor is what it is called.
        Some(Entry::Fd(n)) => encode(files::fd_guest_name(n).map(Entry::Link)),
    }
}

fn decode(reply: &[u8]) -> Option<Option<Entry>> {
    let (&tag, data) = reply.split_first()?;
    Some(match tag {
        FILE => Some(Entry::File(data.to_vec())),
        LINK => Some(Entry::Link(String::from_utf8_lossy(data).into_owned())),
        DIR => {
            let mut list = Vec::new();
            let mut at = data;
            while let Some(end) = at.iter().position(|&b| b == 0) {
                let name = String::from_utf8_lossy(&at[..end]).into_owned();
                list.push((name, *at.get(end + 1)?));
                at = &at[end + 2..];
            }
            Some(Entry::Dir(list))
        }
        _ => None,
    })
}

/// Answers the others from now on; a second time changes nothing. False if it cannot.
pub fn serve() -> bool {
    peer::serve(&pipe(std::process::id()), |request| {
        SERVING.set(true);
        let path = String::from_utf8_lossy(request);
        let rest: Vec<&str> = path.split('\0').collect();
        // Fork waits for it: no lock of the memory or of the files is cloned while held.
        let _p = threads::port_host();
        encode(match rest.as_slice() {
            ["", ask @ ..] => Some(Entry::File(
                crate::sys::sched::answer(ask).to_string().into_bytes(),
            )),
            rest => procfs::own_node(rest),
        })
    })
}

/// What `sys::sched::answer` says to `words` in process `pid`: no path has an empty component, so
/// no name in /proc gets there.
pub fn ask_sched(pid: u32, words: &[&str]) -> Option<i64> {
    match ask(pid, &[&[""], words].concat())?? {
        Entry::File(text) => String::from_utf8_lossy(&text).parse().ok(),
        _ => None,
    }
}

/// The node `rest` of process `pid`; None if it does not answer (suspended, or gone).
pub fn ask(pid: u32, rest: &[&str]) -> Option<Option<Entry>> {
    let request = rest.join("\0");
    threads::run_blocking(|| {
        decode(&peer::ask_process(
            pid,
            &pipe(pid),
            request.as_bytes(),
            ANSWER,
        )?)
    })
}
