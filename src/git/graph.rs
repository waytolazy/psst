//! Commit graph lane assignment for the history view.
//!
//! Commits arrive in topological order (children before parents). Each lane
//! "expects" a commit hash. A commit takes a lane expecting it (HEAD's lane
//! if that's one of them, else the leftmost) or a free lane if it's a new
//! branch tip; other lanes expecting it converge into its dot (that's where
//! branches fork). Its first parent always continues straight down its lane;
//! further parents (merges) join a lane already expecting them or open a new
//! one.
//!
//! Each row is described by the line segments in its upper half (row top →
//! commit dot) and lower half (dot → row bottom), so rows can be painted
//! independently (virtualized).

/// A line segment within one half of a row, between lane positions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Edge {
    /// Lane at the start (top for `up`, the dot for `down`).
    pub from: u16,
    /// Lane at the end (the dot for `up`, the bottom for `down`).
    pub to: u16,
    /// Lane whose shade colors this segment.
    pub lane: u16,
    /// Part of HEAD's first-parent chain (drawn brightest).
    pub head: bool,
}

/// Graph data for one commit row.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GraphRow {
    /// Lane of the commit dot.
    pub col: u16,
    /// Segments from the row's top edge to the dot height.
    pub up: Vec<Edge>,
    /// Segments from the dot height to the row's bottom edge.
    pub down: Vec<Edge>,
    /// Number of lane positions used by this row.
    pub width: u16,
    /// The commit is on HEAD's first-parent chain.
    pub on_head: bool,
}

#[derive(Clone, Debug)]
struct Lane {
    hash: String,
    head: bool,
}

/// Incremental lane assigner; feed commits in log order.
#[derive(Clone, Debug, Default)]
pub struct Graph {
    lanes: Vec<Option<Lane>>,
    /// Next commit expected on HEAD's first-parent chain.
    head_next: Option<String>,
}

/// Lanes are stored as `u16`; beyond this the graph just stops growing
/// wider (pathological repos with thousands of open branches).
const MAX_LANES: usize = 4096;

impl Graph {
    /// `head` = hash HEAD points to (if any), for highlighting its lane.
    pub fn new(head: Option<String>) -> Self {
        Graph { lanes: Vec::new(), head_next: head }
    }

    fn free_slot(&mut self) -> usize {
        match self.lanes.iter().position(Option::is_none) {
            Some(i) => i,
            None => {
                if self.lanes.len() < MAX_LANES {
                    self.lanes.push(None);
                    self.lanes.len() - 1
                } else {
                    // Out of lanes: reuse the last one (graph gets imprecise,
                    // but never panics or explodes).
                    self.lanes.len() - 1
                }
            }
        }
    }

    fn find(&self, hash: &str) -> Option<usize> {
        self.lanes.iter().position(|l| l.as_ref().is_some_and(|l| l.hash == hash))
    }

    /// Place the next commit.
    pub fn push(&mut self, hash: &str, parents: &[String]) -> GraphRow {
        let on_head = self.head_next.as_deref() == Some(hash);
        if on_head {
            self.head_next = parents.first().cloned();
        }
        let before_len = self.lanes.len();

        let matches: Vec<usize> = self
            .lanes
            .iter()
            .enumerate()
            .filter(|(_, l)| l.as_ref().is_some_and(|l| l.hash == hash))
            .map(|(i, _)| i)
            .collect();
        let head_match = matches.iter().copied().find(|&i| self.lanes[i].as_ref().is_some_and(|l| l.head));
        let col = match head_match.or(matches.first().copied()) {
            Some(c) => c,
            None => self.free_slot(),
        };

        let mut row = GraphRow { col: col as u16, on_head, ..Default::default() };

        // Upper half: lanes arriving from above.
        let mut continuing = Vec::new();
        for (i, lane) in self.lanes.iter().enumerate() {
            let Some(lane) = lane else { continue };
            if lane.hash == hash {
                row.up.push(Edge { from: i as u16, to: col as u16, lane: i as u16, head: lane.head });
            } else {
                row.up.push(Edge { from: i as u16, to: i as u16, lane: i as u16, head: lane.head });
                continuing.push(i);
            }
        }
        for &m in &matches {
            self.lanes[m] = None;
        }

        // Lower half: parents.
        for (k, p) in parents.iter().enumerate() {
            let head = on_head && k == 0;
            let target = if k == 0 {
                // The first parent continues straight down (col was cleared above).
                self.lanes[col] = Some(Lane { hash: p.clone(), head });
                col
            } else if let Some(j) = self.find(p) {
                j
            } else {
                let j = self.free_slot();
                self.lanes[j] = Some(Lane { hash: p.clone(), head: false });
                j
            };
            row.down.push(Edge { from: col as u16, to: target as u16, lane: target as u16, head });
        }
        for i in continuing {
            if let Some(l) = &self.lanes[i] {
                row.down.push(Edge { from: i as u16, to: i as u16, lane: i as u16, head: l.head });
            }
        }

        let after_len = self.lanes.len();
        while self.lanes.last().is_some_and(Option::is_none) {
            self.lanes.pop();
        }
        row.width = before_len.max(after_len).max(col + 1) as u16;
        row
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(commits: &[(&str, &[&str])], head: Option<&str>) -> Vec<GraphRow> {
        let mut g = Graph::new(head.map(str::to_string));
        commits
            .iter()
            .map(|(h, ps)| {
                let ps: Vec<String> = ps.iter().map(|s| s.to_string()).collect();
                g.push(h, &ps)
            })
            .collect()
    }

    fn e(from: u16, to: u16) -> (u16, u16) {
        (from, to)
    }

    fn pairs(edges: &[Edge]) -> Vec<(u16, u16)> {
        let mut v: Vec<(u16, u16)> = edges.iter().map(|e| (e.from, e.to)).collect();
        v.sort_unstable();
        v
    }

    #[test]
    fn linear() {
        let rows = run(&[("c", &["b"]), ("b", &["a"]), ("a", &[])], Some("c"));
        assert!(rows.iter().all(|r| r.col == 0 && r.width == 1 && r.on_head));
        assert_eq!(pairs(&rows[0].up), vec![]);
        assert_eq!(pairs(&rows[0].down), vec![e(0, 0)]);
        assert_eq!(pairs(&rows[1].up), vec![e(0, 0)]);
        assert_eq!(pairs(&rows[2].down), vec![]);
        assert!(rows[1].up[0].head && rows[1].down[0].head);
    }

    #[test]
    fn branch_and_merge() {
        // m merges c into b; both fork from a.
        let rows = run(&[("m", &["b", "c"]), ("c", &["a"]), ("b", &["a"]), ("a", &[])], Some("m"));
        assert_eq!(rows[0].col, 0);
        assert_eq!(pairs(&rows[0].down), vec![e(0, 0), e(0, 1)]);
        assert!(rows[0].down.iter().find(|x| x.to == 0).unwrap().head);
        assert!(!rows[0].down.iter().find(|x| x.to == 1).unwrap().head);
        // c in lane 1; its parent a is new → lane 1 continues.
        assert_eq!(rows[1].col, 1);
        assert_eq!(pairs(&rows[1].up), vec![e(0, 0), e(1, 1)]);
        assert_eq!(pairs(&rows[1].down), vec![e(0, 0), e(1, 1)]);
        assert!(!rows[1].on_head);
        // b in lane 0 (head chain); its first parent continues straight down
        // lane 0 even though lane 1 also expects a.
        assert_eq!(rows[2].col, 0);
        assert!(rows[2].on_head);
        assert_eq!(pairs(&rows[2].down), vec![e(0, 0), e(1, 1)]);
        // a: both lanes converge into HEAD's lane (the fork point).
        assert_eq!(rows[3].col, 0);
        assert!(rows[3].on_head);
        assert_eq!(pairs(&rows[3].up), vec![e(0, 0), e(1, 0)]);
        assert!(rows[3].up.iter().find(|x| x.from == 0).unwrap().head);
        assert!(!rows[3].up.iter().find(|x| x.from == 1).unwrap().head);
        assert_eq!(rows[3].width, 2);
        assert!(rows[3].down.is_empty());
    }

    #[test]
    fn octopus() {
        let rows = run(&[("o", &["a", "b", "c"]), ("a", &["r"]), ("b", &["r"]), ("c", &["r"]), ("r", &[])], None);
        assert_eq!(pairs(&rows[0].down), vec![e(0, 0), e(0, 1), e(0, 2)]);
        assert_eq!(rows[0].width, 3);
        assert_eq!((rows[1].col, rows[2].col, rows[3].col), (0, 1, 2));
        // Each branch keeps its lane down to the common root.
        assert_eq!(pairs(&rows[2].down), vec![e(0, 0), e(1, 1), e(2, 2)]);
        assert_eq!(pairs(&rows[3].down), vec![e(0, 0), e(1, 1), e(2, 2)]);
        // r: three lanes converge.
        assert_eq!(rows[4].col, 0);
        assert_eq!(pairs(&rows[4].up), vec![e(0, 0), e(1, 0), e(2, 0)]);
        assert_eq!(rows[4].width, 3);
    }

    #[test]
    fn multiple_roots_and_late_tips() {
        // Two unrelated histories interleaved, plus a tip appearing late.
        let rows = run(
            &[("x", &["y"]), ("p", &["q"]), ("y", &[]), ("t", &["q"]), ("q", &[])],
            Some("x"),
        );
        assert_eq!(rows[0].col, 0);
        assert_eq!(rows[1].col, 1);
        assert!(rows[1].up.iter().all(|u| u.from == 0 && u.to == 0));
        assert_eq!(rows[2].col, 0);
        assert_eq!(pairs(&rows[2].down), vec![e(1, 1)]);
        // Lane 0 is free again: the late tip reuses it and runs down to q.
        assert_eq!(rows[3].col, 0);
        assert_eq!(pairs(&rows[3].up), vec![e(1, 1)]);
        assert_eq!(pairs(&rows[3].down), vec![e(0, 0), e(1, 1)]);
        assert_eq!(rows[4].col, 0);
        assert_eq!(pairs(&rows[4].up), vec![e(0, 0), e(1, 0)]);
        assert!(rows[4].down.is_empty());
        assert_eq!(rows[4].width, 2);
    }

    #[test]
    fn merge_parent_joins_existing_lane() {
        // m2 merges x, which is also the first parent of a later commit y.
        let rows = run(&[("y", &["x"]), ("m2", &["base", "x"]), ("x", &["base"]), ("base", &[])], Some("m2"));
        assert_eq!(rows[0].col, 0);
        assert_eq!(rows[1].col, 1);
        // Second parent x is already expected in lane 0: the merge line joins it.
        assert_eq!(pairs(&rows[1].down), vec![e(0, 0), e(1, 0), e(1, 1)]);
        assert_eq!(rows[2].col, 0);
        // base: lane 1 (HEAD's chain) wins the dot.
        assert_eq!(rows[3].col, 1);
        assert!(rows[3].on_head);
        assert_eq!(pairs(&rows[3].up), vec![e(0, 1), e(1, 1)]);
    }

    #[test]
    fn missing_parent_keeps_lane_and_unknown_commit_is_new_lane() {
        // Shallow history: parent never shows up; lane stays open, no panic.
        let rows = run(&[("a", &["gone"]), ("b", &[])], None);
        assert_eq!(rows[1].col, 1);
        assert_eq!(pairs(&rows[1].up), vec![e(0, 0)]);
        assert_eq!(pairs(&rows[1].down), vec![e(0, 0)]);
    }

    #[test]
    fn many_lanes_do_not_panic() {
        let mut g = Graph::new(None);
        for i in 0..(MAX_LANES + 50) {
            g.push(&format!("tip{i}"), &[format!("p{i}")]);
        }
        let r = g.push("x", &[]);
        assert!(r.width as usize <= MAX_LANES);
    }
}
