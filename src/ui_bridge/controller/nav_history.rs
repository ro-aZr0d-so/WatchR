//! Browser-like page history behind the top bar's back and forward buttons.

const MAX_ENTRIES: usize = 50;

pub(in crate::ui_bridge) struct NavHistory {
    entries: Vec<String>,
    index: usize,
}

impl NavHistory {
    pub(super) fn new(start: &str) -> Self {
        Self {
            entries: vec![start.to_string()],
            index: 0,
        }
    }

    /// Records a page change. Re-reporting the current page (as happens after
    /// `back`/`forward` themselves change the page) is ignored.
    pub(super) fn visit(&mut self, page: &str) {
        if self.entries[self.index] == page {
            return;
        }
        self.entries.truncate(self.index + 1);
        self.entries.push(page.to_string());
        if self.entries.len() > MAX_ENTRIES {
            self.entries.remove(0);
        }
        self.index = self.entries.len() - 1;
    }

    pub(super) fn back(&mut self) -> Option<String> {
        self.index = self.index.checked_sub(1)?;
        Some(self.entries[self.index].clone())
    }

    pub(super) fn forward(&mut self) -> Option<String> {
        let next = self.entries.get(self.index + 1)?.clone();
        self.index += 1;
        Some(next)
    }

    pub(super) fn can_back(&self) -> bool {
        self.index > 0
    }

    pub(super) fn can_forward(&self) -> bool {
        self.index + 1 < self.entries.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn back_and_forward_walk_the_history() {
        let mut h = NavHistory::new("discover");
        h.visit("explore");
        h.visit("detail");
        assert_eq!(h.back().as_deref(), Some("explore"));
        h.visit("explore"); // the page change caused by back() itself
        assert_eq!(h.back().as_deref(), Some("discover"));
        assert!(!h.can_back());
        assert_eq!(h.back(), None);
        assert_eq!(h.forward().as_deref(), Some("explore"));
        assert_eq!(h.forward().as_deref(), Some("detail"));
        assert!(!h.can_forward());
    }

    #[test]
    fn a_new_visit_drops_the_forward_entries() {
        let mut h = NavHistory::new("discover");
        h.visit("explore");
        h.back();
        h.visit("library");
        assert!(!h.can_forward());
        assert_eq!(h.back().as_deref(), Some("discover"));
    }

    #[test]
    fn history_is_capped() {
        let mut h = NavHistory::new("p0");
        for i in 1..=MAX_ENTRIES + 10 {
            h.visit(&format!("p{i}"));
        }
        let mut steps = 0;
        while h.back().is_some() {
            steps += 1;
        }
        assert_eq!(steps, MAX_ENTRIES - 1);
    }
}
