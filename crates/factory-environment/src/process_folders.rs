//! Which folders the programs of a session are in (#493).
//!
//! An agent that works in a checkout of its own mostly stays where it was
//! started: only the programs it starts go there. So their folders say more
//! of where it works than its own. Read from the system's process table, by
//! no program started for it, and folders only: what a program is called, or
//! was given to do, is not looked at.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;

/// One process: its parent, and when it started in a unit of the system's own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Process {
    parent: u32,
    started: u64,
}

/// The folders of everything each of `roots` has started, directly or not,
/// the newest program's first. A root that is not running has no entry, so
/// whoever remembered its number knows to ask for it again.
pub fn below(roots: &[u32]) -> BTreeMap<u32, Vec<PathBuf>> {
    if roots.is_empty() {
        return BTreeMap::new();
    }
    let table = system::table();
    descendants(&table, roots)
        .into_iter()
        .map(|(root, pids)| {
            let mut seen = BTreeSet::new();
            let folders = pids.into_iter().filter_map(system::folder);
            (
                root,
                folders
                    .filter(|folder| seen.insert(folder.clone()))
                    .collect(),
            )
        })
        .collect()
}

/// Everything below each root that is in the table, newest first.
fn descendants(table: &HashMap<u32, Process>, roots: &[u32]) -> BTreeMap<u32, Vec<u32>> {
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for (pid, process) in table {
        children.entry(process.parent).or_default().push(*pid);
    }
    roots
        .iter()
        .filter(|root| table.contains_key(root))
        .map(|root| {
            let (mut found, mut next) = (BTreeSet::new(), vec![*root]);
            while let Some(pid) = next.pop() {
                for child in children.get(&pid).into_iter().flatten() {
                    // The table is not one moment: a number may be there twice.
                    if child != root && found.insert(*child) {
                        next.push(*child);
                    }
                }
            }
            let mut found: Vec<u32> = found.into_iter().collect();
            found.sort_by_key(|pid| std::cmp::Reverse((table[pid].started, *pid)));
            (*root, found)
        })
        .collect()
}

#[cfg(target_os = "macos")]
mod system {
    use super::Process;
    use std::collections::HashMap;
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    use std::path::PathBuf;

    /// One fixed-size answer about one process, or none: it is gone, or it is
    /// not this user's.
    fn info<T>(pid: u32, flavor: libc::c_int) -> Option<T> {
        let size = std::mem::size_of::<T>() as libc::c_int;
        let mut value = std::mem::MaybeUninit::<T>::zeroed();
        // SAFETY: the kernel writes at most `size` bytes into `value`, which
        // is that large, and both structs asked for are plain data.
        let got = unsafe {
            libc::proc_pidinfo(
                pid as libc::c_int,
                flavor,
                0,
                value.as_mut_ptr().cast(),
                size,
            )
        };
        // SAFETY: all of it was written.
        (got == size).then(|| unsafe { value.assume_init() })
    }

    pub(super) fn table() -> HashMap<u32, Process> {
        // SAFETY: with no buffer it only says how many there are.
        let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
        // Some room for the ones that start meanwhile.
        let mut pids = vec![0 as libc::pid_t; count.max(0) as usize + 64];
        let bytes = std::mem::size_of_val(pids.as_slice()) as libc::c_int;
        // SAFETY: the buffer is `bytes` long.
        let count = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
        pids.truncate(count.max(0) as usize);
        pids.into_iter()
            .filter(|pid| *pid > 0)
            .filter_map(|pid| {
                let about: libc::proc_bsdinfo = info(pid as u32, libc::PROC_PIDTBSDINFO)?;
                let started = about.pbi_start_tvsec * 1_000_000 + about.pbi_start_tvusec;
                Some((
                    pid as u32,
                    Process {
                        parent: about.pbi_ppid,
                        started,
                    },
                ))
            })
            .collect()
    }

    pub(super) fn folder(pid: u32) -> Option<PathBuf> {
        let about: libc::proc_vnodepathinfo = info(pid, libc::PROC_PIDVNODEPATHINFO)?;
        let path = about.pvi_cdir.vip_path.as_flattened();
        let bytes: Vec<u8> = path
            .iter()
            .take_while(|c| **c != 0)
            .map(|c| *c as u8)
            .collect();
        (!bytes.is_empty()).then(|| PathBuf::from(OsStr::from_bytes(&bytes)))
    }
}

#[cfg(target_os = "linux")]
mod system {
    use super::Process;
    use std::collections::HashMap;
    use std::path::PathBuf;

    pub(super) fn table() -> HashMap<u32, Process> {
        let Ok(entries) = std::fs::read_dir("/proc") else {
            return HashMap::new();
        };
        entries
            .flatten()
            .filter_map(|entry| {
                let pid: u32 = entry.file_name().to_str()?.parse().ok()?;
                Some((
                    pid,
                    process(&std::fs::read_to_string(entry.path().join("stat")).ok()?)?,
                ))
            })
            .collect()
    }

    /// From `/proc/<pid>/stat`. The name in it is in brackets and may hold
    /// anything, brackets too, so what counts starts after the last one.
    fn process(stat: &str) -> Option<Process> {
        let fields: Vec<&str> = stat.rsplit_once(')')?.1.split_whitespace().collect();
        Some(Process {
            parent: fields.get(1)?.parse().ok()?,
            started: fields.get(19)?.parse().ok()?,
        })
    }

    pub(super) fn folder(pid: u32) -> Option<PathBuf> {
        std::fs::read_link(format!("/proc/{pid}/cwd")).ok()
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod system {
    use super::Process;
    use std::collections::HashMap;
    use std::path::PathBuf;

    pub(super) fn table() -> HashMap<u32, Process> {
        HashMap::new()
    }

    pub(super) fn folder(_pid: u32) -> Option<PathBuf> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everything_below_a_root_is_found_newest_first_and_nothing_beside_it() {
        let table = HashMap::from([
            (
                10,
                Process {
                    parent: 1,
                    started: 1,
                },
            ),
            (
                11,
                Process {
                    parent: 10,
                    started: 2,
                },
            ),
            (
                12,
                Process {
                    parent: 11,
                    started: 9,
                },
            ),
            (
                13,
                Process {
                    parent: 10,
                    started: 5,
                },
            ),
            (
                20,
                Process {
                    parent: 1,
                    started: 7,
                },
            ),
            // Two that name each other, as a reused number can.
            (
                30,
                Process {
                    parent: 31,
                    started: 1,
                },
            ),
            (
                31,
                Process {
                    parent: 30,
                    started: 1,
                },
            ),
        ]);
        let found = descendants(&table, &[10, 20, 30, 99]);
        assert_eq!(found[&10], [12, 13, 11]);
        assert_eq!(found[&20], Vec::<u32>::new());
        assert_eq!(found[&30], [31]);
        assert!(
            !found.contains_key(&99),
            "it is not running, which is another answer than nothing"
        );
    }

    /// The real table: a program this test started, in a folder of its own.
    #[test]
    fn a_program_is_seen_in_the_folder_it_works_in() {
        let folder = std::env::temp_dir().join(format!("factory-programs-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let folder = folder.canonicalize().unwrap();
        // The shell stays where it is, and what it starts goes there.
        let mut shell = std::process::Command::new("sh")
            .args(["-c", "(cd \"$1\" && exec sleep 30) & wait", "sh"])
            .arg(&folder)
            .spawn()
            .unwrap();
        let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let mut seen = Vec::new();
        while !seen.contains(&folder) && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(20));
            seen = below(&[shell.id()]).remove(&shell.id()).unwrap_or_default();
        }
        let _ = std::process::Command::new("pkill")
            .args(["-P", &shell.id().to_string()])
            .status();
        let _ = shell.kill();
        let _ = shell.wait();
        std::fs::remove_dir_all(&folder).ok();
        assert!(seen.contains(&folder), "{seen:?}");
    }
}
