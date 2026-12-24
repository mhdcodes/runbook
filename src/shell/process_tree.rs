//! Ends a shell's commands along with it. Killing bash alone leaves the command it was
//! running, and anything that command started, alive and reparented, and a restart must not
//! leave a server holding its port.

use std::collections::{HashMap, VecDeque};
use std::time::Duration;

/// How long a process gets to exit on SIGHUP and SIGTERM before SIGKILL.
const GRACE: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug)]
pub struct Process {
    pub pid: i32,
    pub parent: i32,
    pub group: i32,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct ProcessTree {
    /// Every descendant of the root, not the root itself.
    pub pids: Vec<i32>,
    /// Their process groups, without the caller's own.
    pub groups: Vec<i32>,
}

/// The descendants of `root`, and the process groups to signal. A job started with job control
/// has a group of its own, which also holds children that left the tree (reparented after
/// their parent exited).
pub fn tree_of(root: i32, table: &[Process], own_pid: i32) -> ProcessTree {
    let mut children: HashMap<i32, Vec<i32>> = HashMap::new();
    let mut group_of: HashMap<i32, i32> = HashMap::new();
    for process in table {
        group_of.insert(process.pid, process.group);
        children
            .entry(process.parent)
            .or_default()
            .push(process.pid);
    }
    let children_of = |pid: i32| children.get(&pid).cloned().unwrap_or_default();

    let mut tree = ProcessTree::default();
    let mut queue: VecDeque<i32> = children_of(root).into();
    while let Some(pid) = queue.pop_front() {
        if pid == own_pid || tree.pids.contains(&pid) {
            continue;
        }
        tree.pids.push(pid);
        queue.extend(children_of(pid));
    }
    let own_group = group_of.get(&own_pid);
    for pid in &tree.pids {
        let group = group_of[pid];
        if Some(&group) != own_group && group > 1 && !tree.groups.contains(&group) {
            tree.groups.push(group);
        }
    }
    tree
}

/// Every process there is, from /proc.
fn processes() -> Vec<Process> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let pid = entry.file_name().to_str()?.parse().ok()?;
            let stat = std::fs::read_to_string(entry.path().join("stat")).ok()?;
            // `pid (name) state ppid pgrp …`; the name may hold spaces and parentheses.
            let mut fields = stat[stat.rfind(')')? + 1..].split_whitespace().skip(1);
            let parent = fields.next()?.parse().ok()?;
            let group = fields.next()?.parse().ok()?;
            Some(Process { pid, parent, group })
        })
        .collect()
}

/// Sends SIGINT to the last command `shell` started, in the process group of its own that job
/// control gave it.
pub fn interrupt_last_child(shell: i32) {
    let children = processes()
        .into_iter()
        .filter(|p| p.parent == shell && p.group == p.pid);
    if let Some(last) = children.max_by_key(|process| process.pid) {
        send(-last.group, libc::SIGINT);
    }
}

/// Sends SIGHUP (what closing a terminal sends) and SIGTERM to every process under `root`,
/// SIGHUP to `root` itself, then SIGKILL to what is left after a grace period.
pub fn end_tree(root: i32) {
    // Before killing the root: once it is gone, its children can't be found by parent.
    let tree = tree_of(root, &processes(), std::process::id() as i32);
    signal(&tree, libc::SIGHUP);
    signal(&tree, libc::SIGTERM);
    send(root, libc::SIGHUP);
    if tree.pids.is_empty() {
        return;
    }
    std::thread::spawn(move || {
        std::thread::sleep(GRACE);
        signal(&tree, libc::SIGKILL);
    });
}

fn signal(tree: &ProcessTree, signal: i32) {
    for group in &tree.groups {
        send(-group, signal);
    }
    for pid in &tree.pids {
        send(*pid, signal);
    }
}

fn send(target: i32, signal: i32) {
    // SAFETY: kill only takes numbers. It fails when the process is already gone.
    unsafe {
        libc::kill(target, signal);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TABLE: &[(i32, i32, i32)] = &[
        (1, 0, 1),
        (500, 1, 500),
        (900, 500, 500),
        (1000, 900, 1000),
        (1001, 1000, 1001),
        (1002, 1001, 1001),
        (1003, 1002, 1001),
        (1100, 1000, 1000),
        (2000, 1, 1001),
    ];

    fn tree(root: i32, own_pid: i32) -> ProcessTree {
        let table: Vec<_> = TABLE
            .iter()
            .map(|&(pid, parent, group)| Process { pid, parent, group })
            .collect();
        tree_of(root, &table, own_pid)
    }

    #[test]
    fn finds_every_descendant_and_their_groups() {
        let expected = ProcessTree {
            pids: vec![1001, 1100, 1002, 1003],
            groups: vec![1001, 1000],
        };
        assert_eq!(tree(1000, 500), expected);
    }

    #[test]
    fn never_signals_the_caller_or_its_group() {
        let tree = tree(500, 900);
        assert!(!tree.groups.contains(&500));
        assert!(!tree.pids.contains(&900));
    }

    #[test]
    fn is_empty_for_a_root_without_children() {
        assert_eq!(tree(1003, 500), ProcessTree::default());
    }
}
