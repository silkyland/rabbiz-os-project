//! Shell screen transitions, shell-surface tap dispatch, and app launching.

use crate::state::De;

impl De {
    pub(crate) fn quick_settings_accessibility_action(
        &mut self,
        target: u64,
        action: accesskit::Action,
    ) {
        use crate::runtime::accessibility::{QUICK_POWER_ID, QUICK_SETTINGS_ID, QUICK_TILE_BASE};
        use crate::shell_ui::panel_ui::PanelKind;

        if action != accesskit::Action::Click
            || !self.panels.shown()
            || self.panels.kind() != PanelKind::Quick
        {
            return;
        }
        let size = de_api::Size::new(self.output.width as i32, self.output.height as i32);
        let layout = de_ui::panels::quick_layout(size);
        let pos = if (QUICK_TILE_BASE..QUICK_TILE_BASE + 12).contains(&target) {
            let index = (target - QUICK_TILE_BASE) as usize;
            let rect = if index < de_ui::panels::WIDE_TILES {
                layout.wide[index]
            } else {
                layout.round[index - de_ui::panels::WIDE_TILES]
            };
            rect.center()
        } else if target == QUICK_SETTINGS_ID {
            layout.settings.center()
        } else if target == QUICK_POWER_ID {
            layout.power.center()
        } else {
            return;
        };
        self.panel_tap(pos);
    }

    pub(crate) fn home_accessibility_action(&mut self, target: u64, action: accesskit::Action) {
        use crate::runtime::accessibility::{DOCK_BASE, DRAWER_ID, GRID_BASE, SEARCH_ID};
        use accesskit::Action;
        use de_ui::home::HomeHit;

        if self.foreground != crate::state::Foreground::Shell
            || self.nav.current != de_ui::nav::Screen::Home
            || self.locked()
        {
            return;
        }
        let prefs = self.app_prefs.prefs().clone();
        let ordered = self.catalog.home_order(&prefs);
        let dock = self.catalog.dock(&prefs);
        let page_start = self.home_page * de_ui::home::PAGE_SIZE;
        let page_len = ordered
            .len()
            .saturating_sub(page_start)
            .min(de_ui::home::PAGE_SIZE);
        let size = de_api::Size::new(self.output.width as i32, self.output.height as i32);
        let hit = if target == SEARCH_ID {
            Some(HomeHit::Search)
        } else if target == DRAWER_ID {
            Some(HomeHit::Drawer)
        } else if (GRID_BASE..GRID_BASE + de_ui::home::PAGE_SIZE as u64).contains(&target) {
            let index = (target - GRID_BASE) as usize;
            (index < page_len).then_some(HomeHit::Grid(index))
        } else if (DOCK_BASE..DOCK_BASE + 6).contains(&target) {
            let index = (target - DOCK_BASE) as usize;
            (index < dock.len()).then_some(HomeHit::Dock(index))
        } else {
            None
        };
        let Some(hit) = hit else {
            return;
        };
        if action == Action::Focus {
            self.home_focus = Some(hit);
            self.shell_dirty = true;
            self.needs_present = true;
        } else if action == Action::Click {
            self.home_focus = Some(hit);
            if let Some(rect) = de_ui::home::focus_rect(size, hit, dock.len()) {
                self.on_shell_tap(de_api::Point::new(rect.x + rect.w / 2, rect.y + rect.h / 2));
            }
        }
    }

    pub(crate) fn drawer_accessibility_action(
        &mut self,
        target: u64,
        action: accesskit::Action,
        data: Option<accesskit::ActionData>,
    ) {
        use crate::runtime::accessibility::{DRAWER_APP_BASE, DRAWER_SEARCH_ID};
        use accesskit::Action;
        use de_ui::nav::Screen;

        if self.foreground != crate::state::Foreground::Shell
            || self.nav.current != Screen::Drawer
            || self.locked()
        {
            return;
        }
        let ids = self.visible_ids();
        let query = self.navigation.search_query.to_lowercase();
        let filtered: Vec<String> = ids
            .into_iter()
            .filter(|id| {
                self.catalog.find(id).is_some_and(|entry| {
                    query.trim().is_empty()
                        || entry.name.to_lowercase().contains(query.trim())
                        || id.to_lowercase().contains(query.trim())
                })
            })
            .collect();
        let valid = target == DRAWER_SEARCH_ID
            || (target >= DRAWER_APP_BASE && (target - DRAWER_APP_BASE) < filtered.len() as u64);
        if !valid {
            return;
        }
        if action == Action::SetValue && target == DRAWER_SEARCH_ID {
            if let Some(accesskit::ActionData::Value(value)) = data {
                self.navigation.search_query = value.to_string();
                self.navigation.drawer_scroll = 0;
                self.drawer_focus = Some(DRAWER_SEARCH_ID);
                self.shell_dirty = true;
                self.needs_present = true;
            }
            return;
        }
        self.drawer_focus = Some(target);
        if action == Action::Focus {
            if target >= DRAWER_APP_BASE {
                let index = (target - DRAWER_APP_BASE) as usize;
                self.navigation.drawer_scroll = de_ui::drawer::focus_scroll_offset(
                    de_api::Size::new(self.output.width as i32, self.output.height as i32),
                    if query.trim().is_empty() {
                        crate::runtime::accessibility::drawer_recent_count(self)
                    } else {
                        0
                    },
                    filtered.len(),
                    index,
                    self.navigation.drawer_scroll,
                );
            }
            self.shell_dirty = true;
            self.needs_present = true;
        } else if action == Action::Click {
            if target == DRAWER_SEARCH_ID {
                let rect = de_ui::drawer::search_rect(de_api::Size::new(
                    self.output.width as i32,
                    self.output.height as i32,
                ));
                self.on_shell_tap(rect.center());
            } else {
                let index = (target - DRAWER_APP_BASE) as usize;
                if let Some(id) = filtered.get(index) {
                    let id = id.clone();
                    self.try_launch(&id, None);
                }
            }
        }
    }

    fn set_first_run_language(&mut self, locale: de_ui::i18n::Locale) {
        self.first_run_locale = locale;
        self.strings = de_ui::i18n::Strings::load(locale);
        self.first_run_save_error = false;
        self.shell_dirty = true;
        self.needs_present = true;
    }

    /// Switch the screen to a shell surface (app keeps running).
    pub(crate) fn show_shell(&mut self, screen: de_ui::nav::Screen) {
        use crate::state::Foreground;
        use de_ui::nav::Screen;
        let screen = if self.app_prefs.prefs().first_run_complete {
            screen
        } else {
            Screen::FirstRun
        };
        let from_overview = self.nav.current == Screen::Recents
            && self.foreground == Foreground::Shell
            && self.morph.is_none();
        let animate_overview = !self.motion_clock.motion_restricted();
        if screen == Screen::Home && from_overview && animate_overview {
            self.fade_recents(false);
            return;
        }
        if screen == Screen::Recents && !from_overview {
            self.navigation.recents_from_app = self.foreground == Foreground::App
                || self.morph.as_ref().is_some_and(|m| m.window.is_some());
        }
        if screen == Screen::Recents {
            if self
                .morph
                .as_ref()
                .is_some_and(|m| m.phase == crate::morph::Phase::Recents)
                || self.release_home_to_recents()
            {
                return;
            }
            if from_overview {
                if self.navigation.recents_fade.is_some() {
                    self.fade_recents(true);
                }
                return;
            }
            self.reset_recents_pager();
            self.prepare_recents_backdrop();
        }
        let fade_in =
            screen == Screen::Recents && self.foreground == Foreground::Shell && animate_overview;
        self.navigation.recents_fade = None;
        if matches!(self.foreground, Foreground::App) {
            // The window is still presented — grab its last frame for the
            // recents card before the shell takes over.
            self.capture_topmost();
        }
        self.morph = None;
        self.launch.cancel();
        self.foreground = Foreground::Shell;
        self.focus_foreground();
        self.nav.current = screen;
        if fade_in {
            self.fade_recents(true);
        }
        self.shell_dirty = true;
        self.needs_present = true;
    }

    /// Tap on a shell screen: icon → launch, search pill → search,
    /// recents card → back to the app.
    pub(super) fn on_shell_tap(&mut self, pos: de_api::Point) {
        use crate::state::Foreground;
        use de_ui::nav::Screen;
        if !matches!(self.foreground, Foreground::Shell) {
            return;
        }
        // The media island owns taps in its band (expand / transport / collapse).
        if self.media_tap(pos) {
            self.needs_present = true;
            return;
        }
        let size = de_api::Size::new(self.output.width as i32, self.output.height as i32);
        match self.nav.current {
            Screen::Home => {
                let prefs = self.app_prefs.prefs().clone();
                let ordered: Vec<String> = self
                    .catalog
                    .home_order(&prefs)
                    .iter()
                    .map(|e| e.id.clone())
                    .collect();
                let on_page = ordered
                    .len()
                    .saturating_sub(self.home_page * de_ui::home::PAGE_SIZE)
                    .min(de_ui::home::PAGE_SIZE);
                let dock: Vec<String> = self
                    .catalog
                    .dock(&prefs)
                    .iter()
                    .map(|e| e.id.clone())
                    .collect();
                match de_ui::home::hit_test(size, pos, on_page, dock.len()) {
                    Some(de_ui::home::HomeHit::Grid(i)) => {
                        let id = ordered[self.home_page * de_ui::home::PAGE_SIZE + i].clone();
                        self.try_launch(
                            &id,
                            de_ui::home::icon_rect(size, de_ui::home::HomeHit::Grid(i), dock.len()),
                        );
                    }
                    Some(de_ui::home::HomeHit::Dock(i)) => {
                        if let Some(id) = dock.get(i).cloned() {
                            self.try_launch(
                                &id,
                                de_ui::home::icon_rect(
                                    size,
                                    de_ui::home::HomeHit::Dock(i),
                                    dock.len(),
                                ),
                            );
                        }
                    }
                    Some(de_ui::home::HomeHit::Drawer) => {
                        self.open_drawer_animated(None, 0.0);
                    }
                    Some(de_ui::home::HomeHit::Search) => {
                        if self.catalog.find(de_config::identity::SEARCH).is_some() {
                            self.try_launch(de_config::identity::SEARCH, None);
                        } else if std::process::Command::new("setsid")
                            .arg("rabbiz-search")
                            .stdin(std::process::Stdio::null())
                            .stdout(std::process::Stdio::null())
                            .stderr(std::process::Stdio::null())
                            .spawn()
                            .is_ok()
                        {
                            self.needs_present = true;
                        } else {
                            self.navigation.search_query.clear();
                            self.nav.go(Screen::Search);
                            self.shell_im.set_visible(true);
                            self.shell_dirty = true;
                            self.needs_present = true;
                        }
                    }
                    None => {}
                }
            }
            Screen::Search => {
                let query = self.navigation.search_query.clone();
                let rows = self.search_rows();
                if let Some(i) = de_ui::search::hit_test_for_query(size, &query, &rows, pos) {
                    if let Some(row) = rows.get(i) {
                        if row.id == "web-search" {
                            self.open_web_search(&query);
                        } else {
                            let rect = de_ui::search::icon_rect_for_query(size, &query, &rows, i);
                            self.try_launch(&row.id, rect);
                        }
                    }
                } else if pos.y < 180 {
                    self.shell_im.set_visible(true);
                }
            }
            Screen::Drawer => {
                let recent = self.recent_drawer_icons();
                let ids = self.visible_ids();
                let apps = self.app_icons(&ids);
                let query = self.navigation.search_query.clone();
                match de_ui::drawer::hit_test_with_query(
                    size,
                    &recent,
                    &apps,
                    &query,
                    self.navigation.drawer_scroll,
                    pos,
                ) {
                    Some(de_ui::drawer::DrawerHit::App(id)) => {
                        let cx = de_api::Rect::new(size.w / 2 - 56, size.h / 2 - 56, 112, 112);
                        self.try_launch(&id, Some(cx));
                    }
                    Some(de_ui::drawer::DrawerHit::Search) => {
                        self.shell_im.set_visible(true);
                        self.shell_dirty = true;
                        self.needs_present = true;
                    }
                    Some(de_ui::drawer::DrawerHit::Letter(letter)) => {
                        if let Some(y) = de_ui::drawer::scroll_for_letter(&apps, &letter) {
                            self.navigation.drawer_scroll = y;
                            self.shell_dirty = true;
                            self.needs_present = true;
                        }
                    }
                    None => {}
                }
            }
            Screen::Error => match de_ui::error::hit_test(size, pos) {
                Some(de_ui::error::ErrorHit::Wait) if self.space.elements().next().is_some() => {
                    self.launch_error = None;
                    self.foreground = Foreground::App;
                    self.focus_foreground();
                    self.needs_present = true;
                }
                Some(de_ui::error::ErrorHit::Wait | de_ui::error::ErrorHit::Close) => {
                    self.launch_error = None;
                    self.show_shell(Screen::Home);
                }
                None => {}
            },
            Screen::FirstRun => {
                match de_ui::first_run::hit_test(size, self.default_form_factor, pos) {
                    Some(de_ui::first_run::Hit::Thai) => {
                        self.set_first_run_language(de_ui::i18n::Locale::Th);
                    }
                    Some(de_ui::first_run::Hit::English) => {
                        self.set_first_run_language(de_ui::i18n::Locale::En);
                    }
                    Some(de_ui::first_run::Hit::Finish) => {
                        let language = self.first_run_locale.code();
                        if self.app_prefs.finish_first_run(language).is_ok() {
                            self.catalog = de_apps::catalog::Catalog::scan(
                                &crate::state::shell_locales_vec_for(Some(language)),
                            );
                            self.icon_cache.clear();
                            self.home_ui.invalidate();
                            self.first_run_save_error = false;
                            self.show_shell(Screen::Home);
                        } else {
                            self.first_run_save_error = true;
                            self.shell_dirty = true;
                            self.needs_present = true;
                        }
                    }
                    None => {}
                }
            }
            Screen::Power => self.power_menu_tap(pos, false),
            Screen::Recents => {
                if self.morph.is_some() {
                    return;
                }
                let windows = self.recent_windows();
                let index = self.navigation.recents_pager.pos();
                self.release_recents_pager(0.0);
                match de_ui::recents::hit_test(size, windows.len(), index, pos) {
                    Some(de_ui::recents::RecentsHit::ClearAll) => {
                        for w in windows {
                            if let Some(t) = w.toplevel() {
                                t.send_close();
                            }
                        }
                        self.show_shell(Screen::Home);
                    }
                    Some(de_ui::recents::RecentsHit::Card(idx)) => {
                        if let Some(window) = windows.into_iter().nth(idx) {
                            self.navigation.recents_fade = None;
                            self.restore_recent(window, de_ui::recents::card_at(size, idx, index));
                        }
                    }
                    None => self.show_shell(Screen::Home),
                }
            }
            _ => {}
        }
    }

    /// Open `query` in the configured default search engine (Google by default)
    /// using the browser, then bring Chrome to the foreground if already open.
    pub(crate) fn open_web_search(&mut self, query: &str) {
        let q = query.trim();
        if q.is_empty() {
            return;
        }
        let url = de_config::prefs::search_url(&self.app_prefs.prefs().search_engine, q);
        self.shell_im.set_visible(false);
        self.navigation.search_query.clear();
        self.shell_dirty = true;
        self.needs_present = true;

        let chrome = std::path::Path::new("/opt/google/chrome/google-chrome");
        let mut cmd = if chrome.exists() {
            let mut c = std::process::Command::new("setsid");
            c.arg(chrome)
                .args([
                    "--disable-gpu",
                    "--ozone-platform=wayland",
                    "--no-first-run",
                    "--no-default-browser-check",
                    "--touch-events=enabled",
                    "--enable-pinch",
                    "--force-device-scale-factor=1.25",
                    "--disable-component-update",
                    "--password-store=basic",
                    "--enable-wayland-ime",
                ])
                .arg(&url);
            c
        } else {
            let mut c = std::process::Command::new("setsid");
            c.arg("xdg-open").arg(&url);
            c
        };
        let _ = cmd
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();

        // If Chrome is already running, raise its existing window immediately.
        if let Some(window) = self.recent_windows().into_iter().find(|w| {
            w.toplevel().is_some_and(|t| {
                let id = crate::snapshots::window_app_id(t).to_lowercase();
                id.contains("chrome") || id.contains("browser")
            })
        }) {
            self.show_app_window(&window);
        }
    }

    /// Spawn an app through the launch contract; failures go to the error
    /// screen, the pending launch resolves on `new_toplevel`.
    pub fn try_launch(&mut self, desktop_id: &str, source: Option<de_api::Rect>) {
        let desktop_id = de_config::identity::canonical(desktop_id);
        if !self.app_prefs.prefs().first_run_complete {
            self.show_shell(de_ui::nav::Screen::FirstRun);
            return;
        }
        self.launch.cancel();
        self.morph = None;
        if let Some(window) = self.recent_windows().into_iter().find(|w| {
            w.toplevel().is_some_and(|t| {
                let id = crate::snapshots::window_app_id(t);
                id.trim_end_matches(".desktop") == desktop_id.trim_end_matches(".desktop")
            })
        }) {
            self.launch_error = None;
            if let Some(rect) = source.filter(|_| !self.motion_clock.motion_restricted()) {
                self.begin_launch_morph(desktop_id, rect);
                if let Some(morph) = self.morph.as_mut() {
                    morph.reuse_window(window);
                }
                self.needs_present = true;
            } else {
                self.show_app_window(&window);
            }
            return;
        }
        match self.launch.begin(desktop_id) {
            Ok(pid) => {
                eprintln!("launch: {desktop_id} pid={pid}");
                self.launch_error = None;
                if let Some(rect) = source {
                    self.begin_launch_morph(desktop_id, rect);
                }
                self.needs_present = true;
            }
            Err(e) => {
                self.launch_error = Some(format!("{desktop_id}: {e}"));
                self.foreground = crate::state::Foreground::Shell;
                self.focus_foreground();
                self.nav.go(de_ui::nav::Screen::Error);
                self.shell_dirty = true;
                self.needs_present = true;
            }
        }
    }
}
