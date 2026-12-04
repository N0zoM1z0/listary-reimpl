//! Usage history: opened paths (recent folders menu, ranking boost) and
//! which item a query led to (so typing the same thing again ranks it first).

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct History {
    pub paths: Vec<PathUse>,
    pub picks: Vec<Pick>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathUse {
    pub path: String,
    pub is_folder: bool,
    /// Unix seconds of the last use.
    pub last: u64,
    pub count: u32,
}

/// "Typing `query` ended in opening `target`".
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pick {
    pub query: String,
    pub target: String,
    pub last: u64,
    pub count: u32,
}

const MAX_PATHS: usize = 2000;
const MAX_PICKS: usize = 2000;
const DAY: u64 = 86_400;

fn same_path(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b) || a.to_lowercase() == b.to_lowercase()
}

impl History {
    pub fn record_open(&mut self, path: &str, is_folder: bool, now: u64) {
        match self.paths.iter_mut().find(|p| same_path(&p.path, path)) {
            Some(p) => {
                p.count = p.count.saturating_add(1);
                p.last = p.last.max(now);
            }
            None => self.paths.push(PathUse { path: path.to_string(), is_folder, last: now, count: 1 }),
        }
        if self.paths.len() > MAX_PATHS {
            self.paths.sort_by(|a, b| b.last.cmp(&a.last));
            self.paths.truncate(MAX_PATHS);
        }
    }

    pub fn record_pick(&mut self, query: &str, target: &str, now: u64) {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return;
        }
        match self.picks.iter_mut().find(|p| p.query == q && same_path(&p.target, target)) {
            Some(p) => {
                p.count = p.count.saturating_add(1);
                p.last = now;
            }
            None => self.picks.push(Pick { query: q, target: target.to_string(), last: now, count: 1 }),
        }
        if self.picks.len() > MAX_PICKS {
            self.picks.sort_by(|a, b| b.last.cmp(&a.last));
            self.picks.truncate(MAX_PICKS);
        }
    }

    /// Frecency boost of `path`: use count weighted by recency (0 if unused).
    pub fn boost(&self, path: &str, now: u64) -> u32 {
        self.paths.iter().find(|p| same_path(&p.path, path)).map_or(0, |p| frecency(p.count, p.last, now))
    }

    /// Extra boost when `query` previously led to `path`.
    pub fn pick_boost(&self, query: &str, path: &str, now: u64) -> u32 {
        let q = query.trim().to_lowercase();
        self.picks
            .iter()
            .filter(|p| same_path(&p.target, path) && (p.query == q || (q.len() >= 2 && p.query.starts_with(&q))))
            .map(|p| frecency(p.count, p.last, now) * if p.query == q { 4 } else { 2 })
            .max()
            .unwrap_or(0)
    }

    /// Most recently used folders, newest first.
    pub fn recent_folders(&self, n: usize) -> Vec<&PathUse> {
        let mut v: Vec<&PathUse> = self.paths.iter().filter(|p| p.is_folder).collect();
        v.sort_by(|a, b| b.last.cmp(&a.last));
        v.truncate(n);
        v
    }
}

fn frecency(count: u32, last: u64, now: u64) -> u32 {
    let age_days = now.saturating_sub(last) / DAY;
    let weight = match age_days {
        0 => 100,
        1..=3 => 70,
        4..=14 => 50,
        15..=60 => 30,
        _ => 10,
    };
    count.min(1000) * weight
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frecency_orders_by_use() {
        let mut h = History::default();
        let now = 1_800_000_000;
        h.record_open("C:\\a", true, now - 90 * DAY);
        h.record_open("C:\\b", true, now);
        h.record_open("C:\\B", true, now); // same path, case-insensitive
        assert!(h.boost("C:\\b", now) > h.boost("C:\\a", now));
        assert_eq!(h.recent_folders(1)[0].path, "C:\\b");
        h.record_pick("rep", "C:\\docs\\report.docx", now);
        assert!(h.pick_boost("rep", "C:\\docs\\report.docx", now) > h.pick_boost("re", "C:\\docs\\report.docx", now));
        assert_eq!(h.pick_boost("x", "C:\\docs\\report.docx", now), 0);
    }
}
