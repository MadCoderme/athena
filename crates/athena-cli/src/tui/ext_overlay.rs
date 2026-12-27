use athena_ext::{CatalogExtension, ExtensionManager, build_trust_card};
use athena_types::ExtensionTrustCard;
use crossterm::event::{KeyCode, KeyModifiers};

#[derive(Debug, Clone)]
pub enum ExtBrowserEntryKind {
    Installed { enabled: bool, linked: bool },
    Catalog { source: String },
}

#[derive(Debug, Clone)]
pub struct ExtBrowserItem {
    pub id: String,
    pub name: String,
    pub description: String,
    pub source: String,
    pub kind: ExtBrowserEntryKind,
    pub trust_card: Option<ExtensionTrustCard>,
    pub est_context_tokens: u64,
    pub components: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtBrowserAction {
    Continue,
    Close,
    ToggleInstalled { id: String, new_enabled: bool },
    InstallSource { source: String },
}

/// Interactive state for the TUI `/ext` extension browser overlay.
#[derive(Debug, Clone)]
pub struct ExtBrowserState {
    pub items: Vec<ExtBrowserItem>,
    pub filter: String,
    pub selected: usize,
}

impl ExtBrowserState {
    pub fn from_manager(mgr: &ExtensionManager) -> Self {
        let mut items = Vec::new();
        let installed_ids: Vec<String> =
            mgr.extensions.iter().map(|e| e.record.id.clone()).collect();

        for ext in &mgr.extensions {
            let card = build_trust_card(
                &ext.bundle,
                &ext.record.source,
                ext.record.commit_sha.clone(),
                ext.record.trusted,
            );
            items.push(ExtBrowserItem {
                id: ext.record.id.clone(),
                name: ext.record.name.clone(),
                description: ext.bundle.manifest.extension.description.clone(),
                source: ext.record.source.clone(),
                kind: ExtBrowserEntryKind::Installed {
                    enabled: ext.record.enabled,
                    linked: ext.record.linked,
                },
                est_context_tokens: ext.bundle.est_context_tokens,
                components: ext.bundle.components_summary(),
                trust_card: Some(card),
            });
        }

        for cat in ExtensionManager::curated_catalog() {
            if installed_ids.iter().any(|id| id == cat.id) {
                continue;
            }
            items.push(catalog_item(cat));
        }

        Self {
            items,
            filter: String::new(),
            selected: 0,
        }
    }

    pub fn filtered_indices(&self) -> Vec<usize> {
        let q = self.filter.trim().to_lowercase();
        if q.is_empty() {
            return (0..self.items.len()).collect();
        }
        self.items
            .iter()
            .enumerate()
            .filter(|(_, item)| {
                item.id.to_lowercase().contains(&q)
                    || item.name.to_lowercase().contains(&q)
                    || item.description.to_lowercase().contains(&q)
            })
            .map(|(i, _)| i)
            .collect()
    }

    pub fn selected_item(&self) -> Option<&ExtBrowserItem> {
        let idxs = self.filtered_indices();
        let idx = *idxs.get(self.selected)?;
        self.items.get(idx)
    }

    pub fn handle_key(&mut self, code: KeyCode, modifiers: KeyModifiers) -> ExtBrowserAction {
        let idxs = self.filtered_indices();
        match code {
            KeyCode::Esc => ExtBrowserAction::Close,
            KeyCode::Char('c') if modifiers.contains(KeyModifiers::CONTROL) => {
                ExtBrowserAction::Close
            }
            KeyCode::Up | KeyCode::Char('k') if self.filter.is_empty() || code == KeyCode::Up => {
                if !idxs.is_empty() {
                    self.selected = if self.selected == 0 {
                        idxs.len() - 1
                    } else {
                        self.selected - 1
                    };
                }
                ExtBrowserAction::Continue
            }
            KeyCode::Down | KeyCode::Char('j')
                if self.filter.is_empty() || code == KeyCode::Down =>
            {
                if !idxs.is_empty() {
                    self.selected = (self.selected + 1) % idxs.len();
                }
                ExtBrowserAction::Continue
            }
            KeyCode::Backspace => {
                self.filter.pop();
                self.selected = 0;
                ExtBrowserAction::Continue
            }
            KeyCode::Enter => {
                let Some(item) = self.selected_item() else {
                    return ExtBrowserAction::Continue;
                };
                match &item.kind {
                    ExtBrowserEntryKind::Installed { enabled, .. } => {
                        ExtBrowserAction::ToggleInstalled {
                            id: item.id.clone(),
                            new_enabled: !enabled,
                        }
                    }
                    ExtBrowserEntryKind::Catalog { source } => ExtBrowserAction::InstallSource {
                        source: source.clone(),
                    },
                }
            }
            KeyCode::Char(c)
                if !modifiers.contains(KeyModifiers::CONTROL)
                    && !modifiers.contains(KeyModifiers::ALT) =>
            {
                self.filter.push(c);
                self.selected = 0;
                ExtBrowserAction::Continue
            }
            _ => ExtBrowserAction::Continue,
        }
    }
}

fn catalog_item(cat: &CatalogExtension) -> ExtBrowserItem {
    ExtBrowserItem {
        id: cat.id.to_string(),
        name: cat.name.to_string(),
        description: cat.description.to_string(),
        source: cat.source.to_string(),
        kind: ExtBrowserEntryKind::Catalog {
            source: cat.source.to_string(),
        },
        trust_card: None,
        est_context_tokens: 0,
        components: vec!["registry".to_string()],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ext_browser_filters_navigates_and_toggles() {
        let mut state = ExtBrowserState {
            items: vec![
                ExtBrowserItem {
                    id: "alpha".into(),
                    name: "Alpha Tool".into(),
                    description: "First tool".into(),
                    source: "./alpha".into(),
                    kind: ExtBrowserEntryKind::Installed {
                        enabled: true,
                        linked: true,
                    },
                    trust_card: None,
                    est_context_tokens: 110,
                    components: vec!["1 tool(s)".into()],
                },
                ExtBrowserItem {
                    id: "beta-skills".into(),
                    name: "Beta Skills".into(),
                    description: "Catalog pack".into(),
                    source: "github:example/beta".into(),
                    kind: ExtBrowserEntryKind::Catalog {
                        source: "github:example/beta".into(),
                    },
                    trust_card: None,
                    est_context_tokens: 0,
                    components: vec!["registry".into()],
                },
            ],
            filter: String::new(),
            selected: 0,
        };

        assert_eq!(
            state.handle_key(KeyCode::Up, KeyModifiers::NONE),
            ExtBrowserAction::Continue
        );
        assert_eq!(state.selected, 1);
        assert_eq!(
            state.handle_key(KeyCode::Enter, KeyModifiers::NONE),
            ExtBrowserAction::InstallSource {
                source: "github:example/beta".into()
            }
        );

        state.handle_key(KeyCode::Char('a'), KeyModifiers::NONE);
        state.handle_key(KeyCode::Char('l'), KeyModifiers::NONE);
        state.handle_key(KeyCode::Char('p'), KeyModifiers::NONE);
        assert_eq!(state.filtered_indices(), vec![0]);
        assert_eq!(
            state.handle_key(KeyCode::Enter, KeyModifiers::NONE),
            ExtBrowserAction::ToggleInstalled {
                id: "alpha".into(),
                new_enabled: false
            }
        );
        assert_eq!(
            state.handle_key(KeyCode::Esc, KeyModifiers::NONE),
            ExtBrowserAction::Close
        );
    }
}
