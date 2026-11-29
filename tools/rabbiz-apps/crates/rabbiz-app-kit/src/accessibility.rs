//! Semantic accessibility snapshots and deterministic keyboard focus order.
//!
//! These data types are the app-side contract for native accessibility
//! adapters. A snapshot is intentionally optional until an app supplies
//! meaningful labels and actions; an empty tree must never masquerade as a
//! screen-reader-ready interface.

use std::collections::HashSet;

use de_api::Rect;

#[cfg(target_os = "linux")]
pub mod unix;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessibleRole {
    Window,
    Group,
    StaticText,
    Button,
    Checkbox,
    Tab,
    TextField,
    List,
    ListItem,
    Slider,
    Dialog,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessibleAction {
    Focus,
    Activate,
    Toggle,
    Increment,
    Decrement,
    Dismiss,
    SetValue,
}

/// Action requested by the native adapter, including text for SetValue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessibleActionRequest {
    pub target_node: u64,
    pub action: AccessibleAction,
    pub value: Option<String>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct AccessibleState {
    pub enabled: bool,
    pub focused: bool,
    pub selected: bool,
    pub checked: Option<bool>,
    pub expanded: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessibleNode {
    pub id: u64,
    pub parent: Option<u64>,
    pub role: AccessibleRole,
    pub name: String,
    pub value: Option<String>,
    pub bounds: Rect,
    pub state: AccessibleState,
    pub actions: Vec<AccessibleAction>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessibilitySnapshot {
    pub root: u64,
    pub nodes: Vec<AccessibleNode>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SnapshotError {
    Empty,
    DuplicateId(u64),
    MissingRoot(u64),
    RootHasParent,
    MissingParent { node: u64, parent: u64 },
    SelfParent(u64),
    UnreachableNode(u64),
    UnnamedInteractiveNode(u64),
}

impl AccessibilitySnapshot {
    /// Validate tree structure and prevent unlabeled controls from reaching
    /// a screen-reader adapter.
    pub fn validate(&self) -> Result<(), SnapshotError> {
        if self.nodes.is_empty() {
            return Err(SnapshotError::Empty);
        }
        let mut by_id = std::collections::HashMap::with_capacity(self.nodes.len());
        for (index, node) in self.nodes.iter().enumerate() {
            if by_id.insert(node.id, index).is_some() {
                return Err(SnapshotError::DuplicateId(node.id));
            }
        }
        let root_index = *by_id
            .get(&self.root)
            .ok_or(SnapshotError::MissingRoot(self.root))?;
        if self.nodes[root_index].parent.is_some() {
            return Err(SnapshotError::RootHasParent);
        }
        for node in &self.nodes {
            if node.parent == Some(node.id) {
                return Err(SnapshotError::SelfParent(node.id));
            }
            if let Some(parent) = node.parent {
                if !by_id.contains_key(&parent) {
                    return Err(SnapshotError::MissingParent {
                        node: node.id,
                        parent,
                    });
                }
            }
            let interactive = !node.actions.is_empty();
            if interactive && node.name.trim().is_empty() {
                return Err(SnapshotError::UnnamedInteractiveNode(node.id));
            }
        }
        let mut reachable = HashSet::new();
        let mut frontier = vec![self.root];
        while let Some(parent) = frontier.pop() {
            if !reachable.insert(parent) {
                continue;
            }
            frontier.extend(
                self.nodes
                    .iter()
                    .filter(|node| node.parent == Some(parent))
                    .map(|node| node.id),
            );
        }
        if let Some(node) = self.nodes.iter().find(|node| !reachable.contains(&node.id)) {
            return Err(SnapshotError::UnreachableNode(node.id));
        }
        Ok(())
    }

    #[must_use]
    pub fn focusable_ids(&self) -> Vec<u64> {
        self.nodes
            .iter()
            .filter(|node| node.state.enabled && node.actions.contains(&AccessibleAction::Focus))
            .map(|node| node.id)
            .collect()
    }
}

/// Stable, wrapping focus traversal over the order supplied by a screen.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct FocusOrder {
    ids: Vec<u64>,
    focused: Option<u64>,
}

impl FocusOrder {
    pub fn set_ids(&mut self, ids: impl IntoIterator<Item = u64>) {
        let mut seen = HashSet::new();
        self.ids = ids.into_iter().filter(|id| seen.insert(*id)).collect();
        if !self.focused.is_some_and(|id| self.ids.contains(&id)) {
            self.focused = self.ids.first().copied();
        }
    }

    #[must_use]
    pub fn focused(&self) -> Option<u64> {
        self.focused
    }

    #[must_use]
    pub fn focus(&mut self, id: u64) -> bool {
        if self.ids.contains(&id) {
            self.focused = Some(id);
            true
        } else {
            false
        }
    }

    #[must_use]
    pub fn next(&mut self, reverse: bool) -> Option<u64> {
        if self.ids.is_empty() {
            self.focused = None;
            return None;
        }
        let current = self
            .focused
            .and_then(|id| self.ids.iter().position(|candidate| *candidate == id));
        let index = match (current, reverse) {
            (Some(0), true) | (None, true) => self.ids.len() - 1,
            (Some(index), true) => index - 1,
            (Some(index), false) => (index + 1) % self.ids.len(),
            (None, false) => 0,
        };
        self.focused = Some(self.ids[index]);
        self.focused
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn button(id: u64, parent: u64, name: &str) -> AccessibleNode {
        AccessibleNode {
            id,
            parent: Some(parent),
            role: AccessibleRole::Button,
            name: name.into(),
            value: None,
            bounds: Rect::new(0, 0, 48, 48),
            state: AccessibleState {
                enabled: true,
                ..AccessibleState::default()
            },
            actions: vec![AccessibleAction::Focus, AccessibleAction::Activate],
        }
    }

    #[test]
    fn snapshot_requires_unique_connected_tree_and_labeled_controls() {
        let root = AccessibleNode {
            id: 1,
            parent: None,
            role: AccessibleRole::Window,
            name: "Clock".into(),
            value: None,
            bounds: Rect::new(0, 0, 720, 1600),
            state: AccessibleState::default(),
            actions: vec![],
        };
        let valid = AccessibilitySnapshot {
            root: 1,
            nodes: vec![root.clone(), button(2, 1, "Start stopwatch")],
        };
        assert_eq!(valid.validate(), Ok(()));
        assert_eq!(valid.focusable_ids(), vec![2]);

        let mut unlabeled = button(2, 1, " ");
        unlabeled.name.clear();
        assert_eq!(
            AccessibilitySnapshot {
                root: 1,
                nodes: vec![root.clone(), unlabeled],
            }
            .validate(),
            Err(SnapshotError::UnnamedInteractiveNode(2))
        );
        assert_eq!(
            AccessibilitySnapshot {
                root: 1,
                nodes: vec![root.clone(), button(2, 1, "A"), button(2, 1, "B")],
            }
            .validate(),
            Err(SnapshotError::DuplicateId(2))
        );
    }

    #[test]
    fn focus_order_wraps_and_deduplicates() {
        let mut focus = FocusOrder::default();
        focus.set_ids([10, 20, 20, 30]);
        assert_eq!(focus.focused(), Some(10));
        assert_eq!(focus.next(false), Some(20));
        assert_eq!(focus.next(false), Some(30));
        assert_eq!(focus.next(false), Some(10));
        assert_eq!(focus.next(true), Some(30));
        focus.set_ids([20]);
        assert_eq!(focus.focused(), Some(20));
        assert!(!focus.focus(30));
    }
}
