//! Parent/child tree of the processes of one application, for the expandable
//! rows of the applications table. Pure logic: no Win32 calls.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use crate::classify::ProcDetail;
use crate::process::Instance;

/// Process tree of one application; all values are indices into its `procs`.
#[derive(Debug, PartialEq)]
pub struct Tree {
    pub roots: Vec<usize>,
    pub children: Vec<Vec<usize>>,
}

/// One visible process row below an application row.
#[derive(Debug, PartialEq)]
pub struct Row {
    /// Index into the application's `procs`.
    pub proc: usize,
    /// One entry per ancestor level (roots have none): whether the tree line
    /// of that level continues past this row, because the ancestor there has
    /// later siblings. Its length is the depth of the row.
    pub guides: Vec<bool>,
    /// Last among its siblings.
    pub last: bool,
    pub has_children: bool,
    /// Has children and they are shown.
    pub open: bool,
}

/// Larger private memory first; PID breaks ties so the order is stable.
fn bigger_first(procs: &[ProcDetail], a: usize, b: usize) -> Ordering {
    procs[b].private.cmp(&procs[a].private).then(procs[a].pid.cmp(&procs[b].pid))
}

/// Links the processes of one application by parent PID. A process is a root
/// when its parent is not in the application, points to itself, or started
/// after it (the parent PID was reused by another process). Siblings are
/// sorted by private memory, largest first. Cycles are cut at their largest
/// process, so every process appears exactly once.
pub fn build(procs: &[ProcDetail]) -> Tree {
    let by_pid: HashMap<u32, usize> = procs.iter().enumerate().map(|(i, p)| (p.pid, i)).collect();
    let mut parent: Vec<Option<usize>> = procs
        .iter()
        .map(|p| {
            let &i = by_pid.get(&p.parent_pid)?;
            let q = &procs[i];
            (q.pid != p.pid && q.created <= p.created).then_some(i)
        })
        .collect();

    let mut order: Vec<usize> = (0..procs.len()).collect();
    order.sort_by(|&a, &b| bigger_first(procs, a, b));

    // Walk up from each process, largest first. Reaching a process already on
    // the current path means a cycle: it becomes a root. Equal start times are
    // the only way past the reuse check, so this is rare.
    #[derive(Clone, Copy, PartialEq)]
    enum Seen {
        No,
        OnPath,
        Done,
    }
    let mut seen = vec![Seen::No; procs.len()];
    let mut path = Vec::new();
    for &start in &order {
        let mut cur = start;
        loop {
            match seen[cur] {
                Seen::Done => break,
                Seen::OnPath => {
                    parent[cur] = None;
                    break;
                }
                Seen::No => {}
            }
            seen[cur] = Seen::OnPath;
            path.push(cur);
            match parent[cur] {
                Some(p) => cur = p,
                None => break,
            }
        }
        for i in path.drain(..) {
            seen[i] = Seen::Done;
        }
    }

    let mut roots = Vec::new();
    let mut children = vec![Vec::new(); procs.len()];
    for &i in &order {
        match parent[i] {
            Some(p) => children[p].push(i),
            None => roots.push(i),
        }
    }
    Tree { roots, children }
}

/// Visible rows in display order. Children of `collapsed` processes are hidden.
pub fn rows(procs: &[ProcDetail], tree: &Tree, collapsed: &HashSet<Instance>) -> Vec<Row> {
    let mut out = Vec::with_capacity(procs.len());
    // Explicit stack instead of recursion: `(process, guides, last)`, pushed in reverse.
    let mut stack: Vec<(usize, Vec<bool>, bool)> = Vec::new();
    push_siblings(&mut stack, &tree.roots, &[]);
    while let Some((i, guides, last)) = stack.pop() {
        let kids = &tree.children[i];
        let p = &procs[i];
        let open = !kids.is_empty() && !collapsed.contains(&(p.pid, p.created));
        if open {
            let mut below = guides.clone();
            below.push(!last);
            push_siblings(&mut stack, kids, &below);
        }
        out.push(Row { proc: i, guides, last, has_children: !kids.is_empty(), open });
    }
    out
}

fn push_siblings(stack: &mut Vec<(usize, Vec<bool>, bool)>, siblings: &[usize], guides: &[bool]) {
    for (n, &i) in siblings.iter().enumerate().rev() {
        stack.push((i, guides.to_vec(), n + 1 == siblings.len()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(pid: u32, parent_pid: u32, created: u64, private: u64) -> ProcDetail {
        ProcDetail { pid, created, parent_pid, exe: None, private, working_set: 0, cpu_pct: 0.0, listed: false }
    }

    /// `(pid, depth)` of each visible row.
    fn shape(procs: &[ProcDetail], collapsed: &HashSet<Instance>) -> Vec<(u32, usize)> {
        let tree = build(procs);
        rows(procs, &tree, collapsed).iter().map(|r| (procs[r.proc].pid, r.guides.len())).collect()
    }

    #[test]
    fn nests_by_parent_and_sorts_siblings_by_private() {
        // 1 is the main process (its parent 99 is another app); 2..4 are its
        // children, 5 is a child of 3.
        let procs = [p(3, 1, 20, 300), p(1, 99, 10, 100), p(2, 1, 20, 50), p(5, 3, 30, 10), p(4, 1, 20, 500)];
        assert_eq!(shape(&procs, &HashSet::new()), [(1, 0), (4, 1), (3, 1), (5, 2), (2, 1)]);
    }

    #[test]
    fn several_roots_are_sorted_too() {
        let procs = [p(1, 0, 1, 10), p(2, 0, 1, 30), p(3, 2, 2, 5)];
        assert_eq!(shape(&procs, &HashSet::new()), [(2, 0), (3, 1), (1, 0)]);
    }

    #[test]
    fn reused_or_self_parent_makes_a_root() {
        // 2's parent PID 1 now belongs to a process that started after it.
        // 3 points to itself.
        let procs = [p(1, 0, 50, 10), p(2, 1, 20, 20), p(3, 3, 5, 30)];
        assert_eq!(shape(&procs, &HashSet::new()), [(3, 0), (2, 0), (1, 0)]);
    }

    #[test]
    fn cycles_are_cut_at_the_largest_process() {
        // Equal start times get past the reuse check: 1 -> 2 -> 3 -> 1.
        let procs = [p(1, 3, 7, 10), p(2, 1, 7, 30), p(3, 2, 7, 20), p(4, 4, 7, 1)];
        assert_eq!(shape(&procs, &HashSet::new()), [(2, 0), (3, 1), (1, 2), (4, 0)]);
    }

    #[test]
    fn collapsed_processes_hide_their_descendants() {
        let procs = [p(1, 0, 1, 100), p(2, 1, 2, 50), p(3, 2, 3, 10), p(4, 1, 2, 20)];
        let collapsed = HashSet::from([(2, 2)]);
        assert_eq!(shape(&procs, &collapsed), [(1, 0), (2, 1), (4, 1)]);
        let tree = build(&procs);
        let open: Vec<bool> = rows(&procs, &tree, &collapsed).iter().map(|r| r.open).collect();
        assert_eq!(open, [true, false, false]);
        // A different start time is another instance, so it stays expanded.
        let collapsed = HashSet::from([(2, 99)]);
        assert_eq!(shape(&procs, &collapsed).len(), 4);
    }

    #[test]
    fn guides_follow_later_siblings() {
        let procs = [p(1, 0, 1, 100), p(2, 1, 2, 50), p(3, 2, 3, 10), p(4, 1, 2, 20)];
        let tree = build(&procs);
        let rows = rows(&procs, &tree, &HashSet::new());
        let pid = |r: &Row| procs[r.proc].pid;
        assert_eq!(rows.iter().map(pid).collect::<Vec<_>>(), [1, 2, 3, 4]);
        assert_eq!((rows[0].guides.as_slice(), rows[0].last, rows[0].has_children), (&[][..], true, true));
        assert_eq!((rows[1].guides.as_slice(), rows[1].last), (&[false][..], false));
        // 3 sits under 2, which has a later sibling (4), so level 1 continues.
        assert_eq!((rows[2].guides.as_slice(), rows[2].last, rows[2].has_children), (&[false, true][..], true, false));
        assert_eq!((rows[3].guides.as_slice(), rows[3].last), (&[false][..], true));
    }

    #[test]
    fn empty_and_single() {
        assert!(rows(&[], &build(&[]), &HashSet::new()).is_empty());
        let one = [p(7, 1, 1, 1)];
        assert_eq!(shape(&one, &HashSet::new()), [(7, 0)]);
    }
}
