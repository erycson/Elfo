//! `/proc/<pid>/maps`: the line of each mapping, as `fs/proc/task_mmu.c` writes it.

use crate::files::{self, Source};
use crate::ram::RamNode;
use std::fs::File;
use std::sync::Arc;

/// What is behind a mapping, to tell its device and inode. It is asked with no lock of the memory
/// held: the file table comes before it.
pub enum Behind {
    /// Memory of the process alone.
    Nothing,
    /// A file only its name leads to: a program, which is copied when it is loaded.
    Name,
    /// Shared memory that is no file: the kernel says it is a removed `/dev/zero`.
    Shared(Arc<RamNode>),
    Disk(Arc<File>),
    Ram(Arc<RamNode>),
    Copy(Arc<Source>),
}

/// The column of the names.
const NAMES: usize = 73;

/// The major and minor numbers of a `st_dev`.
fn numbers(dev: u64) -> (u64, u64) {
    (
        (dev >> 8 & 0xfff) | (dev >> 32 & !0xfff),
        (dev & 0xff) | (dev >> 12 & 0xffff_ff00),
    )
}

/// The end of a line: device, inode and name. `name` is the full path of a file, or what the mapping
/// is called in Elfo; `head` is the line so far, with the offset.
pub fn finish(head: &str, name: &str, behind: &Behind) -> String {
    const REMOVED: &str = " (deleted)";
    let (dev, ino, name) = match behind {
        Behind::Nothing => match name {
            "[heap]" | "[stack]" => (0, 0, name.to_string()),
            _ => (0, 0, String::new()),
        },
        Behind::Shared(node) => (1, node.meta.ino, format!("/dev/zero{REMOVED}")),
        file => {
            let (dev, ino, links) = files::mapped_identity(name, file).unwrap_or((0, 0, 0));
            let mut seen = if name.ends_with(REMOVED) {
                name.to_string()
            } else {
                files::seen_as(name)
            };
            if links == 0 && !seen.ends_with(REMOVED) {
                seen.push_str(REMOVED);
            }
            (dev, ino, seen)
        }
    };
    let (major, minor) = numbers(dev);
    let line = format!("{head} {major:02x}:{minor:02x} {ino} ");
    if name.is_empty() {
        return line + "\n";
    }
    let name = name.replace('\n', "\\012");
    format!("{line:<width$}{name}\n", width = NAMES)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_is_that_of_the_kernel() {
        let head = "7ffd0000-7ffd1000 rw-p 00000000";
        let line = finish(head, "[stack]", &Behind::Nothing);
        assert_eq!(line.find('['), Some(NAMES));
        assert!(line.starts_with("7ffd0000-7ffd1000 rw-p 00000000 00:00 0 "));
        let line = finish(head, "[anon]", &Behind::Nothing);
        assert_eq!(line, "7ffd0000-7ffd1000 rw-p 00000000 00:00 0 \n");
        assert_eq!(numbers(0x0010_0823), (8, 0x123));
    }
}
