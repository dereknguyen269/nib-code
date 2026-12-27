//! Window-session consent for external language tools; never persisted to disk.
use super::*;
use std::collections::HashMap;

#[derive(Default)]
pub(super) struct WorkspaceTrust {
    decisions: HashMap<PathBuf, bool>,
    pub(super) pool: definition::semantic::SessionPool,
}

impl WorkspaceTrust {
    fn decision(&self, root: &Path) -> Option<bool> {
        self.decisions.get(root).copied()
    }

    fn remember(&mut self, root: PathBuf, allow: bool) {
        self.decisions.insert(root, allow);
    }

    fn clear(&mut self) {
        self.decisions.clear();
        self.pool.revoke();
    }
}

impl Drop for WorkspaceTrust {
    fn drop(&mut self) {
        self.pool.revoke();
    }
}

impl Editor {
    pub(super) fn authorize_language_tool(
        &mut self,
        path: &Path,
        workspace: Option<&Path>,
        language: syntax::Language,
    ) -> Option<PathBuf> {
        let root = definition::semantic::canonical_project_root(path, workspace, language)?;
        if let Some(allowed) = self.trust.decision(&root) {
            return allowed.then_some(root);
        }

        let choice = rfd::MessageDialog::new()
            .set_parent(&*self.window)
            .set_title("Trust this project?")
            .set_description(format!(
                "Language tools can execute project build scripts or plugins. Only trust projects you recognize.\n\n{}\n\nTrust this folder for this window session?",
                root.display()
            ))
            .set_buttons(rfd::MessageButtons::YesNoCancelCustom(
                "Trust Project".into(),
                "Restricted Mode".into(),
                "Cancel".into(),
            ))
            .show();
        use rfd::MessageDialogResult::{Custom, No, Yes};
        let allowed = choice == Yes || matches!(&choice, Custom(label) if label == "Trust Project");
        if allowed || choice == No || matches!(&choice, Custom(label) if label == "Restricted Mode")
        {
            self.trust.remember(root.clone(), allowed);
        }
        allowed.then_some(root)
    }

    pub(super) fn reset_workspace_trust(&mut self) {
        self.trust.clear();
        self.tabs.active.status_error =
            Some("Workspace trust reset. New language tool requests will ask again.".into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trust_does_not_extend_to_other_roots_and_resets() {
        let mut trust = WorkspaceTrust::default();
        let root = PathBuf::from("/project");
        let other = PathBuf::from("/project-other");
        assert_eq!(trust.decision(&root), None);
        trust.remember(root.clone(), true);
        trust.remember(other.clone(), false);
        assert_eq!(trust.decision(&root), Some(true));
        assert_eq!(trust.decision(&other), Some(false));
        assert_eq!(trust.decision(&root.join("nested")), None);
        trust.clear();
        assert_eq!(trust.decision(&root), None);
        assert_eq!(trust.decision(&other), None);
    }
}
