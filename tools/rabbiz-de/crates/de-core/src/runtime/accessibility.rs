//! Native accessibility bridge for compositor-owned shell surfaces.

use std::sync::{Arc, Mutex};

use accesskit::{
    Action, ActionHandler, ActionRequest, ActivationHandler, DeactivationHandler, Node, NodeId,
    Rect, Role, TreeId, TreeInfo, TreeUpdate,
};
use smithay::reexports::calloop::channel::Sender;

use crate::state::{De, Foreground};
use de_ui::nav::Screen;

pub(crate) const SEARCH_ID: u64 = 10;
pub(crate) const DRAWER_ID: u64 = 11;
pub(crate) const GRID_BASE: u64 = 1000;
pub(crate) const DOCK_BASE: u64 = 2000;
pub(crate) const DRAWER_SEARCH_ID: u64 = 20;
pub(crate) const DRAWER_APP_BASE: u64 = 3000;
pub(crate) const QUICK_TILE_BASE: u64 = 4000;
pub(crate) const QUICK_SETTINGS_ID: u64 = 4020;
pub(crate) const QUICK_POWER_ID: u64 = 4021;

#[derive(Debug, Clone)]
pub(crate) struct ShellActionRequest {
    pub(crate) target: u64,
    pub(crate) action: Action,
    pub(crate) data: Option<accesskit::ActionData>,
}

pub(crate) struct InitialShellTree(pub(crate) Arc<Mutex<Option<TreeUpdate>>>);

impl ActivationHandler for InitialShellTree {
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
        self.0.lock().ok().and_then(|tree| tree.clone())
    }
}

pub(crate) struct ShellActionHandler(pub(crate) Sender<ShellActionRequest>);

impl ActionHandler for ShellActionHandler {
    fn do_action(&mut self, request: ActionRequest) {
        if request.target_tree != TreeId::ROOT {
            return;
        }
        let _ = self.0.send(ShellActionRequest {
            target: request.target_node.0,
            action: request.action,
            data: request.data,
        });
    }
}

#[derive(Debug, Default)]
pub(crate) struct ShellDeactivation;

impl DeactivationHandler for ShellDeactivation {
    fn deactivate_accessibility(&mut self) {}
}

/// Construct the compositor's shell tree. Home and Drawer expose their
/// actual controls; other surfaces remain named windows until migrated.
pub(crate) fn shell_tree(de: &De) -> TreeUpdate {
    let size = de_api::Size::new(de.output.width as i32, de.output.height as i32);
    let mut root = Node::new(Role::Window);
    let quick_panel =
        de.panels.shown() && de.panels.kind() == crate::shell_ui::panel_ui::PanelKind::Quick;
    root.set_label(if quick_panel {
        de.strings.get("shade.controls")
    } else {
        screen_name(de)
    });
    let mut nodes = vec![(NodeId(1), root)];
    let mut focus = NodeId(1);

    if quick_panel {
        let model = de.quick_model();
        let layout = de_ui::panels::quick_layout(size);
        let mut group = Node::new(Role::Group);
        group.set_label(de.strings.get("shade.controls"));
        let mut children = Vec::new();
        for (index, tile) in model.tiles.iter().enumerate() {
            let id = QUICK_TILE_BASE + index as u64;
            let rect = if index < de_ui::panels::WIDE_TILES {
                layout.wide[index]
            } else {
                layout.round[index - de_ui::panels::WIDE_TILES]
            };
            let mut node = Node::new(Role::Button);
            node.set_label(&tile.label);
            node.set_description(format!(
                "{}{}",
                tile.detail,
                if tile.available {
                    ""
                } else {
                    " — unavailable"
                }
            ));
            if tile.available {
                node.add_action(Action::Click);
            }
            if de.quick_focus == Some(id) {
                focus = NodeId(id);
            }
            node.set_bounds(accesskit_rect(rect));
            children.push(NodeId(id));
            nodes.push((NodeId(id), node));
        }
        group.set_children(children);
        nodes.push((NodeId(2), group));

        let mut settings = Node::new(Role::Button);
        settings.set_label(de.strings.get("settings.title"));
        settings.add_action(Action::Click);
        settings.set_bounds(accesskit_rect(layout.settings));
        if de.quick_focus == Some(QUICK_SETTINGS_ID) {
            focus = NodeId(QUICK_SETTINGS_ID);
        }
        nodes.push((NodeId(QUICK_SETTINGS_ID), settings));

        let mut power = Node::new(Role::Button);
        power.set_label(de.strings.get("power.title"));
        power.add_action(Action::Click);
        power.set_bounds(accesskit_rect(layout.power));
        if de.quick_focus == Some(QUICK_POWER_ID) {
            focus = NodeId(QUICK_POWER_ID);
        }
        nodes.push((NodeId(QUICK_POWER_ID), power));
        if let Some((_, root)) = nodes.first_mut() {
            root.set_children([NodeId(2), NodeId(QUICK_SETTINGS_ID), NodeId(QUICK_POWER_ID)]);
        }
    } else if de.foreground == Foreground::Shell
        && de.nav.current == Screen::Home
        && !de.locked()
        && !de.panels.shown()
        && de.shell_menu.is_none()
    {
        let prefs = de.app_prefs.prefs().clone();
        let ordered: Vec<_> = de.catalog.home_order(&prefs).into_iter().collect();
        let dock: Vec<_> = de.catalog.dock(&prefs).into_iter().collect();
        let page_start = de.home_page * de_ui::home::PAGE_SIZE;
        let page_len = ordered
            .len()
            .saturating_sub(page_start)
            .min(de_ui::home::PAGE_SIZE);
        let mut home_group = Node::new(Role::Group);
        home_group.set_label(de.strings.get("home.app_grid"));
        let mut home_children = Vec::new();
        for (i, entry) in ordered.iter().skip(page_start).take(page_len).enumerate() {
            let id = GRID_BASE + i as u64;
            let hit = de_ui::home::HomeHit::Grid(i);
            let mut node = action_node(Role::Button, &entry.name, hit, size, dock.len());
            node.set_description(entry.generic_name.as_str());
            home_children.push(NodeId(id));
            if de.home_focus == Some(hit) {
                focus = NodeId(id);
            }
            nodes.push((NodeId(id), node));
        }
        home_group.set_children(home_children);
        nodes.push((NodeId(2), home_group));

        let mut search = action_node(
            Role::Button,
            de.strings.get("home.search_pill"),
            de_ui::home::HomeHit::Search,
            size,
            dock.len(),
        );
        search.set_description(de.strings.get("home.open_search"));
        if de.home_focus == Some(de_ui::home::HomeHit::Search) {
            focus = NodeId(SEARCH_ID);
        }
        nodes.push((NodeId(SEARCH_ID), search));

        let mut drawer = action_node(
            Role::Button,
            de.strings.get("drawer.title"),
            de_ui::home::HomeHit::Drawer,
            size,
            dock.len(),
        );
        drawer.set_description(de.strings.get("home.open_drawer"));
        if de.home_focus == Some(de_ui::home::HomeHit::Drawer) {
            focus = NodeId(DRAWER_ID);
        }
        nodes.push((NodeId(DRAWER_ID), drawer));

        let mut dock_group = Node::new(Role::Group);
        dock_group.set_label(de.strings.get("home.pinned_apps"));
        let mut dock_children = Vec::new();
        for (i, entry) in dock.iter().enumerate() {
            let id = DOCK_BASE + i as u64;
            let hit = de_ui::home::HomeHit::Dock(i);
            let node = action_node(Role::Button, &entry.name, hit, size, dock.len());
            dock_children.push(NodeId(id));
            if de.home_focus == Some(hit) {
                focus = NodeId(id);
            }
            nodes.push((NodeId(id), node));
        }
        dock_group.set_children(dock_children);
        nodes.push((NodeId(3), dock_group));
        if let Some((_, root)) = nodes.first_mut() {
            root.set_children([NodeId(SEARCH_ID), NodeId(2), NodeId(DRAWER_ID), NodeId(3)]);
        }
    } else if de.foreground == Foreground::Shell
        && de.nav.current == Screen::Drawer
        && !de.locked()
        && !de.panels.shown()
        && de.shell_menu.is_none()
    {
        let ids = de.visible_ids();
        let query = de.navigation.search_query.as_str();
        let entries: Vec<_> = ids
            .iter()
            .filter_map(|id| de.catalog.find(id))
            .filter(|entry| {
                let q = query.trim().to_lowercase();
                q.is_empty()
                    || entry.name.to_lowercase().contains(&q)
                    || entry.id.to_lowercase().contains(&q)
            })
            .collect();
        let mut search = Node::new(Role::TextInput);
        search.set_label(de.strings.get("common.search"));
        search.set_value(query);
        search.add_action(Action::Focus);
        search.add_action(Action::Click);
        search.add_action(Action::SetValue);
        let search_rect = de_ui::drawer::search_rect(size);
        search.set_bounds(accesskit_rect(search_rect));
        if de.drawer_focus == Some(DRAWER_SEARCH_ID) {
            focus = NodeId(DRAWER_SEARCH_ID);
        }
        nodes.push((NodeId(DRAWER_SEARCH_ID), search));

        let mut group = Node::new(Role::Group);
        group.set_label(de.strings.get("home.app_grid"));
        let mut children = Vec::new();
        let recent_len = if query.trim().is_empty() {
            drawer_recent_count(de)
        } else {
            0
        };
        let scroll = de.navigation.drawer_scroll;
        for (index, entry) in entries.iter().enumerate() {
            let id = DRAWER_APP_BASE + index as u64;
            let mut node = Node::new(Role::Button);
            node.set_label(&entry.name);
            node.set_description(&entry.generic_name);
            node.add_action(Action::Focus);
            node.add_action(Action::Click);
            if let Some(rect) =
                de_ui::drawer::app_focus_rect(size, recent_len, entries.len(), index, scroll)
            {
                node.set_bounds(accesskit_rect(rect));
            }
            if de.drawer_focus == Some(id) {
                focus = NodeId(id);
            }
            children.push(NodeId(id));
            nodes.push((NodeId(id), node));
        }
        group.set_children(children);
        nodes.push((NodeId(2), group));
        if let Some((_, root)) = nodes.first_mut() {
            root.set_children([NodeId(DRAWER_SEARCH_ID), NodeId(2)]);
        }
    }

    let root_id = NodeId(1);
    TreeUpdate {
        nodes,
        tree: Some(TreeInfo {
            toolkit_name: Some("Rabbiz DE".into()),
            toolkit_version: Some(env!("CARGO_PKG_VERSION").into()),
            ..TreeInfo::new(root_id)
        }),
        tree_id: TreeId::ROOT,
        focus,
    }
}

fn accesskit_rect(rect: de_api::Rect) -> Rect {
    Rect {
        x0: f64::from(rect.x),
        y0: f64::from(rect.y),
        x1: f64::from(rect.right()),
        y1: f64::from(rect.bottom()),
    }
}

fn action_node(
    role: Role,
    label: &str,
    hit: de_ui::home::HomeHit,
    size: de_api::Size,
    dock_len: usize,
) -> Node {
    let mut node = Node::new(role);
    node.set_label(label);
    node.add_action(Action::Focus);
    node.add_action(Action::Click);
    if let Some(rect) = de_ui::home::focus_rect(size, hit, dock_len) {
        node.set_bounds(Rect {
            x0: f64::from(rect.x),
            y0: f64::from(rect.y),
            x1: f64::from(rect.right()),
            y1: f64::from(rect.bottom()),
        });
    }
    node
}

pub(crate) fn home_focus_order(page_len: usize, dock_len: usize) -> Vec<de_ui::home::HomeHit> {
    use de_ui::home::HomeHit;
    let mut controls = vec![HomeHit::Search];
    controls.extend((0..page_len.min(de_ui::home::PAGE_SIZE)).map(HomeHit::Grid));
    controls.push(HomeHit::Drawer);
    controls.extend((0..dock_len.min(6)).map(HomeHit::Dock));
    controls
}

pub(crate) fn drawer_focus_order(app_len: usize) -> Vec<u64> {
    let mut controls = vec![DRAWER_SEARCH_ID];
    controls.extend((0..app_len).map(|index| DRAWER_APP_BASE + index as u64));
    controls
}

pub(crate) fn quick_tile_focus_order(tile_len: usize) -> Vec<u64> {
    (0..tile_len.min(de_ui::panels::WIDE_TILES + de_ui::panels::ROUND_TILES))
        .map(|index| QUICK_TILE_BASE + index as u64)
        .chain([QUICK_SETTINGS_ID, QUICK_POWER_ID])
        .collect()
}

pub(crate) fn drawer_recent_count(de: &De) -> usize {
    let mut ids: Vec<String> = de
        .recent_windows()
        .into_iter()
        .filter_map(|window| window.toplevel().map(crate::snapshots::window_app_id))
        .collect();
    if ids.len() < 4 {
        let prefs = de.app_prefs.prefs().clone();
        for entry in de
            .catalog
            .dock(&prefs)
            .into_iter()
            .chain(de.catalog.home_order(&prefs))
        {
            if ids.len() >= 4 {
                break;
            }
            if !ids.iter().any(|id| id == &entry.id) {
                ids.push(entry.id.clone());
            }
        }
    }
    ids.len().min(4)
}

fn screen_name(de: &De) -> &str {
    match de.nav.current {
        Screen::Home => de.strings.get("home.title"),
        Screen::Search => de.strings.get("common.search"),
        Screen::Drawer => de.strings.get("drawer.title"),
        Screen::Recents => de.strings.get("recents.title"),
        Screen::Shade => de.strings.get("shade.notifications"),
        Screen::Lock => de.strings.get("lock.unlock_hint"),
        Screen::FirstRun => de.strings.get("first_run.title"),
        Screen::Error => "Error",
        Screen::Boot => "Starting Rabbiz",
        Screen::QuickSettings => de.strings.get("shade.controls"),
        Screen::Osd => "On-screen display",
        Screen::Power => "Power menu",
        Screen::Screenshot => "Screenshot",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn home_focus_order_is_stable_and_bounded() {
        assert_eq!(
            home_focus_order(2, 2),
            vec![
                de_ui::home::HomeHit::Search,
                de_ui::home::HomeHit::Grid(0),
                de_ui::home::HomeHit::Grid(1),
                de_ui::home::HomeHit::Drawer,
                de_ui::home::HomeHit::Dock(0),
                de_ui::home::HomeHit::Dock(1),
            ]
        );
        let full = home_focus_order(usize::MAX, usize::MAX);
        assert_eq!(
            full.iter()
                .filter(|hit| matches!(hit, de_ui::home::HomeHit::Grid(_)))
                .count(),
            de_ui::home::PAGE_SIZE
        );
        assert_eq!(
            full.iter()
                .filter(|hit| matches!(hit, de_ui::home::HomeHit::Dock(_)))
                .count(),
            6
        );
    }

    #[test]
    fn drawer_focus_order_starts_at_search_and_keeps_stable_app_ids() {
        assert_eq!(
            drawer_focus_order(3),
            vec![
                DRAWER_SEARCH_ID,
                DRAWER_APP_BASE,
                DRAWER_APP_BASE + 1,
                DRAWER_APP_BASE + 2
            ]
        );
    }

    #[test]
    fn quick_settings_accessibility_ids_follow_visible_tile_order() {
        let ids = quick_tile_focus_order(de_ui::panels::WIDE_TILES + de_ui::panels::ROUND_TILES);
        assert_eq!(ids.len(), 14);
        assert_eq!(ids[0], QUICK_TILE_BASE);
        assert_eq!(ids[11], QUICK_TILE_BASE + 11);
        assert_eq!(ids[12], QUICK_SETTINGS_ID);
        assert_eq!(ids[13], QUICK_POWER_ID);
        assert_eq!(quick_tile_focus_order(usize::MAX).len(), 14);
    }
}
