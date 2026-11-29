//! Conversion from the app-kit semantic tree to AccessKit's AT-SPI tree.

use std::io::Write;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex, mpsc};

use accesskit::{
    Action, ActionData, ActionHandler, ActionRequest, ActivationHandler, DeactivationHandler, Node,
    NodeId, Rect as AccessRect, Role, TreeId, TreeInfo, TreeUpdate,
};

use super::{
    AccessibilitySnapshot, AccessibleAction, AccessibleActionRequest, AccessibleRole, SnapshotError,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConversionError {
    InvalidSnapshot(SnapshotError),
}

impl From<SnapshotError> for ConversionError {
    fn from(value: SnapshotError) -> Self {
        Self::InvalidSnapshot(value)
    }
}

pub fn to_tree_update(snapshot: &AccessibilitySnapshot) -> Result<TreeUpdate, ConversionError> {
    snapshot.validate()?;
    let root = NodeId(snapshot.root);
    let mut nodes = Vec::with_capacity(snapshot.nodes.len());
    let focus = snapshot
        .nodes
        .iter()
        .find(|node| node.state.focused)
        .map(|node| NodeId(node.id))
        .unwrap_or(root);

    for semantic in &snapshot.nodes {
        let role = match semantic.role {
            AccessibleRole::Window => Role::Window,
            AccessibleRole::Group => Role::GenericContainer,
            AccessibleRole::StaticText => Role::Label,
            AccessibleRole::Button => Role::Button,
            AccessibleRole::Checkbox => Role::CheckBox,
            AccessibleRole::Tab => Role::Tab,
            AccessibleRole::TextField => Role::TextInput,
            AccessibleRole::List => Role::List,
            AccessibleRole::ListItem => Role::ListItem,
            AccessibleRole::Slider => Role::Slider,
            AccessibleRole::Dialog => Role::Dialog,
        };
        let mut node = Node::new(role);
        node.set_label(semantic.name.as_str());
        if let Some(value) = &semantic.value {
            node.set_value(value.as_str());
        }
        if !semantic.state.enabled && semantic.role != AccessibleRole::Window {
            node.set_disabled();
        }
        if semantic.state.selected {
            node.set_selected(true);
        }
        if let Some(checked) = semantic.state.checked {
            node.set_toggled(checked.into());
        }
        if let Some(expanded) = semantic.state.expanded {
            node.set_expanded(expanded);
        }
        for action in &semantic.actions {
            node.add_action(match action {
                AccessibleAction::Focus => Action::Focus,
                AccessibleAction::Activate | AccessibleAction::Toggle => Action::Click,
                AccessibleAction::Increment => Action::Increment,
                AccessibleAction::Decrement => Action::Decrement,
                AccessibleAction::Dismiss => Action::Collapse,
                AccessibleAction::SetValue => Action::SetValue,
            });
        }
        let children: Vec<_> = snapshot
            .nodes
            .iter()
            .filter(|candidate| candidate.parent == Some(semantic.id))
            .map(|candidate| NodeId(candidate.id))
            .collect();
        if !children.is_empty() {
            node.set_children(children);
        }
        node.set_bounds(AccessRect {
            x0: semantic.bounds.x as f64,
            y0: semantic.bounds.y as f64,
            x1: semantic.bounds.right() as f64,
            y1: semantic.bounds.bottom() as f64,
        });
        nodes.push((NodeId(semantic.id), node));
    }
    Ok(TreeUpdate {
        nodes,
        tree: Some(TreeInfo {
            toolkit_name: Some("rabbiz-app-kit".into()),
            toolkit_version: Some(env!("CARGO_PKG_VERSION").into()),
            ..TreeInfo::new(root)
        }),
        tree_id: TreeId::ROOT,
        focus,
    })
}

pub struct InitialTreeHandler(pub Arc<Mutex<Option<TreeUpdate>>>);

impl ActivationHandler for InitialTreeHandler {
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
        self.0.lock().ok().and_then(|tree| tree.clone())
    }
}

pub struct AppActionHandler {
    pub sender: mpsc::Sender<AccessibleActionRequest>,
    pub wake: UnixStream,
}

impl ActionHandler for AppActionHandler {
    fn do_action(&mut self, request: ActionRequest) {
        if request.target_tree != TreeId::ROOT {
            return;
        }
        let action = match request.action {
            Action::Focus => AccessibleAction::Focus,
            Action::Click => AccessibleAction::Activate,
            Action::Increment => AccessibleAction::Increment,
            Action::Decrement => AccessibleAction::Decrement,
            Action::Collapse => AccessibleAction::Dismiss,
            Action::SetValue => AccessibleAction::SetValue,
            _ => return,
        };
        let value = match request.data {
            Some(ActionData::Value(value)) => Some(value.to_string()),
            _ => None,
        };
        if self
            .sender
            .send(AccessibleActionRequest {
                target_node: request.target_node.0,
                action,
                value,
            })
            .is_ok()
        {
            let _ = self.wake.write(&[1]);
        }
    }
}

#[derive(Debug, Default)]
pub struct AppDeactivationHandler;

impl DeactivationHandler for AppDeactivationHandler {
    fn deactivate_accessibility(&mut self) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accessibility::{AccessibleNode, AccessibleState};
    use de_api::Rect;

    #[test]
    fn conversion_preserves_hierarchy_label_focus_and_action() {
        let snapshot = AccessibilitySnapshot {
            root: 1,
            nodes: vec![
                AccessibleNode {
                    id: 1,
                    parent: None,
                    role: AccessibleRole::Window,
                    name: "Clock".into(),
                    value: None,
                    bounds: Rect::new(0, 0, 720, 1600),
                    state: AccessibleState::default(),
                    actions: vec![],
                },
                AccessibleNode {
                    id: 2,
                    parent: Some(1),
                    role: AccessibleRole::Button,
                    name: "Start timer".into(),
                    value: None,
                    bounds: Rect::new(12, 32, 48, 48),
                    state: AccessibleState {
                        enabled: true,
                        focused: true,
                        ..AccessibleState::default()
                    },
                    actions: vec![AccessibleAction::Focus, AccessibleAction::Activate],
                },
            ],
        };
        let tree = to_tree_update(&snapshot).unwrap();
        assert_eq!(tree.focus, NodeId(2));
        assert_eq!(tree.tree.as_ref().unwrap().root, NodeId(1));
        assert_eq!(tree.nodes[0].1.children(), &[NodeId(2)]);
        assert_eq!(tree.nodes[1].1.label(), Some("Start timer"));
        assert!(tree.nodes[1].1.supports_action(Action::Click));
    }

    #[test]
    fn atspi_click_is_queued_as_a_semantic_app_event() {
        let (sender, receiver) = mpsc::channel();
        let (wake, mut wake_reader) = UnixStream::pair().unwrap();
        let mut handler = AppActionHandler { sender, wake };
        handler.do_action(ActionRequest {
            action: Action::Click,
            target_tree: TreeId::ROOT,
            target_node: NodeId(42),
            data: None,
        });
        assert!(matches!(
            receiver.try_recv(),
            Ok(AccessibleActionRequest {
                target_node: 42,
                action: AccessibleAction::Activate,
                value: None,
            })
        ));
        let mut byte = [0];
        std::io::Read::read_exact(&mut wake_reader, &mut byte).unwrap();
        assert_eq!(byte, [1]);
    }

    #[test]
    fn atspi_set_value_preserves_text_payload() {
        let (sender, receiver) = mpsc::channel();
        let (wake, _) = UnixStream::pair().unwrap();
        let mut handler = AppActionHandler { sender, wake };
        handler.do_action(ActionRequest {
            action: Action::SetValue,
            target_tree: TreeId::ROOT,
            target_node: NodeId(11),
            data: Some(ActionData::Value("rabbiz search".into())),
        });
        assert_eq!(
            receiver.try_recv(),
            Ok(AccessibleActionRequest {
                target_node: 11,
                action: AccessibleAction::SetValue,
                value: Some("rabbiz search".into()),
            })
        );
    }
}
