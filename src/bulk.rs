//! Many small file operations on the host at once. NTFS makes writers of one folder wait for each
//! other, so each job stays in one folder and the threads work in different ones.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

const THREADS: usize = 8;
/// Files of one folder that make one job when removing: in a huge folder, deletes still gain from
/// several threads.
const SHARE: usize = 256;

/// Calls `f` for every item. The items of one job run in order, on one thread.
pub fn each<T: Sync>(jobs: &[Vec<T>], f: impl Fn(&T) + Sync) {
    let next = AtomicUsize::new(0);
    let work = || {
        while let Some(job) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) {
            job.iter().for_each(&f);
        }
    };
    let cpus = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
    let extra = cpus.min(THREADS).min(jobs.len()).saturating_sub(1);
    std::thread::scope(|s| {
        for _ in 0..extra {
            s.spawn(work);
        }
        work();
    });
}

/// Lists the files under `dir` as jobs. Links are not followed.
fn files_of(dir: &Path, jobs: &mut Vec<Vec<PathBuf>>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut job = Vec::new();
    for e in entries.flatten() {
        match e.file_type() {
            Ok(t) if t.is_dir() => files_of(&e.path(), jobs),
            Ok(t) if t.is_file() => {
                job.push(e.path());
                if job.len() == SHARE {
                    jobs.push(std::mem::take(&mut job));
                }
            }
            _ => {}
        }
    }
    if !job.is_empty() {
        jobs.push(job);
    }
}

/// `remove_dir_all` with the files deleted by several threads.
pub fn remove_tree(dir: &Path) -> std::io::Result<()> {
    if fs::symlink_metadata(dir)?.is_dir() {
        let mut jobs = Vec::new();
        files_of(dir, &mut jobs);
        each(&jobs, |f| {
            let _ = fs::remove_file(f);
        });
    }
    // Folders, links and whatever could not be deleted above.
    fs::remove_dir_all(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_a_tree_and_leaves_link_targets_alone() {
        let base = std::env::temp_dir().join(format!("elfo-bulk-{}", std::process::id()));
        let (tree, kept) = (base.join("tree"), base.join("kept"));
        fs::create_dir_all(&kept).unwrap();
        fs::write(kept.join("file"), b"x").unwrap();
        for d in ["a", "b/c"] {
            fs::create_dir_all(tree.join(d)).unwrap();
            for i in 0..300 {
                fs::write(tree.join(d).join(i.to_string()), b"x").unwrap();
            }
        }
        // A junction needs no privilege, unlike a symbolic link.
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .args([tree.join("link"), kept.clone()])
            .output()
            .unwrap();
        assert!(made.status.success());
        remove_tree(&tree).unwrap();
        assert!(!tree.exists());
        assert!(kept.join("file").exists());
        fs::remove_dir_all(&base).unwrap();
    }
}
