//! Find-in-scrollback state and its overlay. The `TerminalPane` owns the
//! state and feeds it keystrokes while the bar is open; the current match is
//! highlighted with the terminal selection.

use gpui::{IntoElement, ParentElement, Styled, div, px};
use xorp_terminal::SearchMatch;

use crate::theme::TerminalTheme;

/// Direction to step through matches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Toward {
    Older,
    Newer,
}

#[derive(Debug, Default)]
pub struct FindState {
    pub query: String,
    matches: Vec<SearchMatch>,
    current: Option<usize>,
}

impl FindState {
    /// Results for a new query: start at the newest match, nearest the
    /// prompt.
    pub fn set_matches(&mut self, matches: Vec<SearchMatch>) {
        self.current = matches.len().checked_sub(1);
        self.matches = matches;
    }

    /// Re-run results for the same query (output may have moved the rows):
    /// stay on the same match if it is still there, else the same index.
    pub fn refresh_matches(&mut self, matches: Vec<SearchMatch>) {
        let previous = self.current.and_then(|i| self.matches.get(i).copied());
        self.current = match previous.and_then(|p| matches.iter().position(|m| *m == p)) {
            Some(i) => Some(i),
            None if matches.is_empty() => None,
            None => Some(self.current.unwrap_or(0).min(matches.len() - 1)),
        };
        self.matches = matches;
    }

    /// Move one match toward older or newer output, wrapping. Matches are
    /// kept oldest first, so older is a lower index.
    pub fn step(&mut self, toward: Toward) -> Option<SearchMatch> {
        let n = self.matches.len();
        if n == 0 {
            self.current = None;
            return None;
        }
        let i = match (self.current, toward) {
            (None, Toward::Older) => n - 1,
            (None, Toward::Newer) => 0,
            (Some(i), Toward::Older) => (i + n - 1) % n,
            (Some(i), Toward::Newer) => (i + 1) % n,
        };
        self.current = Some(i);
        self.current()
    }

    pub fn current(&self) -> Option<SearchMatch> {
        self.current.and_then(|i| self.matches.get(i).copied())
    }

    /// "3/10", "no matches", or empty before anything is typed.
    pub fn status(&self) -> String {
        match (self.query.is_empty(), self.current) {
            (true, _) => String::new(),
            (false, Some(i)) => format!("{}/{}", i + 1, self.matches.len()),
            (false, None) => "no matches".into(),
        }
    }
}

/// The bar pinned to the top-right corner of the terminal.
pub fn render_find_bar(state: &FindState, theme: &TerminalTheme) -> impl IntoElement {
    let mut muted = theme.foreground;
    muted.a *= 0.6;
    div()
        .absolute()
        .top(px(6.))
        .right(px(10.))
        .flex()
        .flex_row()
        .gap(px(10.))
        .px(px(8.))
        .py(px(4.))
        .min_w(px(220.))
        .rounded(px(4.))
        .border_1()
        .border_color(theme.selection)
        .bg(theme.background)
        .text_color(theme.foreground)
        .text_size(px(13.))
        .child(div().flex_grow(1.).child(format!("{}▏", state.query)))
        .child(div().text_color(muted).child(state.status()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use xorp_terminal::GridPoint;

    fn m(row: i32) -> SearchMatch {
        SearchMatch {
            start: GridPoint { col: 0, row },
            end: GridPoint { col: 2, row },
        }
    }

    #[test]
    fn new_results_start_at_newest() {
        let mut f = FindState {
            query: "x".into(),
            ..FindState::default()
        };
        f.set_matches(vec![m(-5), m(-1), m(3)]);
        assert_eq!(f.current(), Some(m(3)));
        assert_eq!(f.status(), "3/3");
    }

    #[test]
    fn next_steps_toward_older_from_the_newest() {
        let mut f = FindState::default();
        f.set_matches(vec![m(-5), m(-1), m(3)]);
        assert_eq!(f.step(Toward::Older), Some(m(-1)));
        assert_eq!(f.step(Toward::Older), Some(m(-5)));
    }

    #[test]
    fn step_wraps_both_ways() {
        let mut f = FindState::default();
        f.set_matches(vec![m(-5), m(-1), m(3)]);
        assert_eq!(f.step(Toward::Newer), Some(m(-5)));
        assert_eq!(f.step(Toward::Older), Some(m(3)));
        assert_eq!(f.step(Toward::Older), Some(m(-1)));
    }

    #[test]
    fn no_matches() {
        let mut f = FindState::default();
        assert_eq!(f.status(), "");
        f.query = "zz".into();
        f.set_matches(vec![]);
        assert_eq!(f.step(Toward::Older), None);
        assert_eq!(f.status(), "no matches");
    }

    #[test]
    fn refresh_keeps_the_same_match_or_clamps() {
        let mut f = FindState::default();
        f.set_matches(vec![m(-5), m(-1), m(3)]);
        f.step(Toward::Older);
        assert_eq!(f.current(), Some(m(-1)));
        f.refresh_matches(vec![m(-9), m(-5), m(-1), m(3)]);
        assert_eq!(f.current(), Some(m(-1)));
        f.refresh_matches(vec![m(-10)]);
        assert_eq!(f.current(), Some(m(-10)));
        f.refresh_matches(vec![]);
        assert_eq!(f.current(), None);
    }
}
