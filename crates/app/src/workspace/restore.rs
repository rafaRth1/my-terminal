//! Collapsed sidebar groups, kept between runs. Sessions are not saved or
//! restored: closing the app ends them.

use gpui::{Context, SharedString};

use super::Workspace;
use crate::saved::{self, SavedState};

impl Workspace {
    /// Reads which sidebar groups were collapsed.
    pub(super) fn load_saved(&mut self) {
        let Some(path) = &self.saved_path else {
            return;
        };
        let (state, error) = saved::load(path);
        if let Some(error) = error {
            eprintln!("my-terminal: saved state: {error}");
        }
        self.collapsed = state
            .collapsed
            .into_iter()
            .map(SharedString::from)
            .collect();
    }

    /// Writes which sidebar groups are collapsed.
    fn save_collapsed(&self) {
        let Some(path) = &self.saved_path else {
            return;
        };
        let mut collapsed: Vec<String> = self.collapsed.iter().map(ToString::to_string).collect();
        collapsed.sort();
        if let Err(err) = saved::save(path, &SavedState { collapsed }) {
            eprintln!(
                "my-terminal: cannot save state to {}: {err}",
                path.display()
            );
        }
    }

    /// Collapses or expands the sidebar group of `project`.
    pub(super) fn toggle_group(&mut self, project: &SharedString, cx: &mut Context<Self>) {
        if !self.collapsed.remove(project) {
            self.collapsed.insert(project.clone());
        }
        self.save_collapsed();
        cx.notify();
    }
}
