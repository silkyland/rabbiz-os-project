//! Native Wayland (`xdg_toplevel` + `wl_shm` + `wl_touch` + `wl_pointer` +
//! `wl_keyboard` + `zwp_text_input_v3`) window runner for `rabbiz-*` apps.

use std::cell::Cell;
use std::collections::HashMap;
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Instant;

use crate::accessibility::unix::{
    AppActionHandler, AppDeactivationHandler, InitialTreeHandler, to_tree_update,
};
pub use crate::app::{AppEvent, AppFrame, AppState, BTN_LEFT};
use crate::theme_watch::ThemeWatcher;
use de_api::{Point, Size};
use de_paint::Canvas;
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState},
    delegate_compositor, delegate_keyboard, delegate_output, delegate_pointer, delegate_registry,
    delegate_seat, delegate_shm, delegate_touch, delegate_xdg_shell, delegate_xdg_window,
    output::{OutputHandler, OutputState},
    reexports::client::{
        Connection, Dispatch, QueueHandle,
        globals::registry_queue_init,
        protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface, wl_touch},
    },
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        Capability, SeatHandler, SeatState,
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers},
        pointer::{PointerEvent, PointerEventKind, PointerHandler},
        touch::TouchHandler,
    },
    shell::{
        WaylandSurface,
        xdg::{
            XdgShell,
            window::{Window, WindowConfigure, WindowDecorations, WindowHandler},
        },
    },
    shm::{Shm, ShmHandler, slot::SlotPool},
};
use wayland_protocols::wp::text_input::zv3::client::{
    zwp_text_input_manager_v3::ZwpTextInputManagerV3,
    zwp_text_input_v3::{ContentHint, ContentPurpose, Event as TiEvent, ZwpTextInputV3},
};

pub struct TextInputCtl {
    ti: Option<ZwpTextInputV3>,
    pending_commit: Option<String>,
    pending_delete_before: u32,
    active: Cell<bool>,
    purpose: Cell<Option<ContentPurpose>>,
}

fn is_system_back(raw_code: u32, keysym: u32) -> bool {
    raw_code == 158 || keysym == 0x1008_ff26
}

impl Default for TextInputCtl {
    fn default() -> Self {
        Self::headless()
    }
}

impl TextInputCtl {
    fn new(ti: Option<ZwpTextInputV3>) -> Self {
        Self {
            ti,
            pending_commit: None,
            pending_delete_before: 0,
            active: Cell::new(false),
            purpose: Cell::new(None),
        }
    }

    /// Create an inert [`TextInputCtl`] for headless tests and simulators.
    #[must_use]
    pub fn headless() -> Self {
        Self::new(None)
    }

    /// Whether the app most recently activated text input without deactivating it.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.active.get()
    }

    /// The active [`ContentPurpose`] requested by the app, if any.
    #[must_use]
    pub fn purpose(&self) -> Option<ContentPurpose> {
        self.purpose.get()
    }

    pub fn activate(&self, purpose: ContentPurpose) {
        self.active.set(true);
        self.purpose.set(Some(purpose));
        if let Some(ti) = &self.ti {
            ti.enable();
            ti.set_content_type(ContentHint::None, purpose);
            ti.commit();
        }
    }

    pub fn set_surrounding(&self, text: &str, cursor_bytes: usize) {
        if let Some(ti) = &self.ti {
            let mut end = text.len().min(3000);
            while end > 0 && !text.is_char_boundary(end) {
                end -= 1;
            }
            let slice = &text[..end];
            let cur = cursor_bytes.min(slice.len()) as i32;
            ti.set_surrounding_text(slice.to_string(), cur, cur);
            ti.commit();
        }
    }

    pub fn deactivate(&self) {
        self.active.set(false);
        self.purpose.set(None);
        if let Some(ti) = &self.ti {
            ti.disable();
            ti.commit();
        }
    }

    fn attach(&mut self, ti: ZwpTextInputV3) {
        self.ti = Some(ti);
    }

    /// Re-send `enable` + `content_type` + `commit` after `zwp_text_input_v3::enter`
    /// when the app already requested text input (e.g. auto-focus on launch or
    /// returning from another surface).
    fn resync_if_active(&self) {
        if !self.active.get() {
            return;
        }
        if let Some(ti) = &self.ti {
            ti.enable();
            if let Some(purpose) = self.purpose.get() {
                ti.set_content_type(ContentHint::None, purpose);
            }
            ti.commit();
        }
    }
}

struct Runner<S: AppState> {
    reg: RegistryState,
    seats: SeatState,
    out: OutputState,
    shm: Shm,
    pool: SlotPool,
    window: Window,
    ti_mgr: Option<ZwpTextInputManagerV3>,
    ti: TextInputCtl,
    ti_focused: bool,
    w: u32,
    h: u32,
    configured: bool,
    dirty: bool,
    animating: bool,
    quit: bool,
    touches: HashMap<i32, Point>,
    pointer_pos: Point,
    pointer_down: bool,
    theme_watcher: ThemeWatcher,
    state: S,
    accessibility: Option<accesskit_unix::Adapter>,
    last_accessibility_snapshot: Option<crate::accessibility::AccessibilitySnapshot>,
    accessibility_tree: Arc<Mutex<Option<accesskit::TreeUpdate>>>,
    accessibility_action_sender: mpsc::Sender<crate::accessibility::AccessibleActionRequest>,
    accessibility_actions: mpsc::Receiver<crate::accessibility::AccessibleActionRequest>,
    accessibility_wake_read: UnixStream,
    accessibility_wake_write: UnixStream,
    window_focused: bool,
    last_tick: Instant,
}

impl<S: AppState> Runner<S> {
    fn poll_theme(&mut self) {
        if self.theme_watcher.poll() {
            self.dirty = true;
        }
    }

    fn draw(&mut self) {
        if !self.configured {
            return;
        }
        let w = self.w.max(1);
        let h = self.h.max(1);
        let theme = self.theme_watcher.current();
        let mut canvas = Canvas::filled(Size::new(w as i32, h as i32), theme.bg);
        self.state.render(&mut canvas, theme);
        let px = canvas.into_pixels();

        let stride = (w * 4) as i32;
        if let Ok((buf, dst)) =
            self.pool
                .create_buffer(w as i32, h as i32, stride, wl_shm::Format::Argb8888)
        {
            for (d, s) in dst
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(px.data.as_chunks::<4>().0.iter())
            {
                d[0] = s[2];
                d[1] = s[1];
                d[2] = s[0];
                d[3] = s[3];
            }
            let surf = self.window.wl_surface();
            surf.damage_buffer(0, 0, w as i32, h as i32);
            if buf.attach_to(surf).is_ok() {
                surf.commit();
            }
        }
        self.sync_accessibility();
        self.dirty = false;
    }

    fn sync_accessibility(&mut self) {
        let Some(snapshot) = self.state.accessibility_snapshot() else {
            return;
        };
        let adapter_missing = self.accessibility.is_none();
        if !adapter_missing && self.last_accessibility_snapshot.as_ref() == Some(&snapshot) {
            return;
        }
        let Ok(tree) = to_tree_update(&snapshot) else {
            return;
        };
        if let Ok(mut current) = self.accessibility_tree.lock() {
            *current = Some(tree.clone());
        }
        self.last_accessibility_snapshot = Some(snapshot);
        if self.accessibility.is_none() {
            let mut adapter = accesskit_unix::Adapter::new(
                InitialTreeHandler(Arc::clone(&self.accessibility_tree)),
                AppActionHandler {
                    sender: self.accessibility_action_sender.clone(),
                    wake: self
                        .accessibility_wake_write
                        .try_clone()
                        .expect("clone accessibility wake stream"),
                },
                AppDeactivationHandler,
            );
            adapter.update_window_focus_state(self.window_focused);
            self.accessibility = Some(adapter);
        }
        if let Some(adapter) = self.accessibility.as_mut() {
            adapter.update_if_active(|| tree);
        }
    }

    fn dispatch_accessibility_actions(&mut self) {
        while let Ok(request) = self.accessibility_actions.try_recv() {
            let frame = self.state.handle_accessibility_request(request, &self.ti);
            self.apply_frame(frame);
        }
    }

    fn dispatch_app(&mut self, ev: AppEvent) {
        let frame = self.state.handle_event(ev, &self.ti);
        self.apply_frame(frame);
    }

    fn apply_frame(&mut self, frame: AppFrame) {
        if self.state.take_minimize_request() {
            self.window.set_minimized();
        }
        if frame.dirty {
            self.dirty = true;
        }
        self.animating = frame.animating;
        if frame.quit {
            self.quit = true;
        }
    }
}

pub fn run_app<S: AppState + 'static>(state: S) {
    let conn = Connection::connect_to_env().expect("Wayland session required");
    let (globals, mut queue) = registry_queue_init(&conn).expect("registry");
    let qh = queue.handle();

    let compositor = CompositorState::bind(&globals, &qh).expect("wl_compositor");
    let xdg_shell = XdgShell::bind(&globals, &qh).expect("xdg_wm_base");
    let shm = Shm::bind(&globals, &qh).expect("wl_shm");
    let ti_mgr = globals
        .bind::<ZwpTextInputManagerV3, Runner<S>, ()>(&qh, 1..=1, ())
        .ok();

    let surface = compositor.create_surface(&qh);
    let window = xdg_shell.create_window(surface, WindowDecorations::ServerDefault, &qh);
    window.set_title(state.title());
    window.set_app_id(crate::identity::canonical(state.app_id()));
    window.commit();

    let w = 720u32;
    let h = 1600u32;
    let pool = SlotPool::new((w * h * 4 * 2) as usize, &shm).expect("shm pool");

    let initial_accessibility_snapshot = state.accessibility_snapshot();
    let accessibility_tree = Arc::new(Mutex::new(
        initial_accessibility_snapshot
            .as_ref()
            .and_then(|snapshot| to_tree_update(snapshot).ok()),
    ));
    let (accessibility_tx, accessibility_actions) = mpsc::channel();
    let (accessibility_wake_read, accessibility_wake_write) =
        UnixStream::pair().expect("accessibility wake stream");
    accessibility_wake_read
        .set_nonblocking(true)
        .expect("set accessibility reader nonblocking");
    accessibility_wake_write
        .set_nonblocking(true)
        .expect("set accessibility writer nonblocking");

    let seats = SeatState::new(&globals, &qh);
    // `SeatState::new` binds seats already in the initial registry without
    // invoking `SeatHandler::new_seat`, so create `zwp_text_input_v3` eagerly
    // for the existing seat (and fall back to `new_seat` for hotplugged ones).
    let initial_ti = ti_mgr.as_ref().and_then(|mgr| {
        seats
            .seats()
            .next()
            .map(|seat| mgr.get_text_input(&seat, &qh, ()))
    });

    let mut runner = Runner {
        reg: RegistryState::new(&globals),
        seats,
        out: OutputState::new(&globals, &qh),
        shm,
        pool,
        window,
        ti_mgr,
        ti: TextInputCtl::new(initial_ti),
        ti_focused: false,
        w,
        h,
        configured: false,
        dirty: true,
        animating: false,
        quit: false,
        touches: HashMap::new(),
        pointer_pos: Point::ZERO,
        pointer_down: false,
        theme_watcher: ThemeWatcher::new(),
        state,
        accessibility: None,
        last_accessibility_snapshot: initial_accessibility_snapshot,
        accessibility_tree,
        accessibility_action_sender: accessibility_tx,
        accessibility_actions,
        accessibility_wake_read,
        accessibility_wake_write,
        window_focused: false,
        last_tick: Instant::now(),
    };

    // While `configured`, poll the Wayland connection fd with a bounded
    // timeout: 8 ms during active animations so Tick keeps a steady cadence,
    // and 500 ms while idle so live Dark/Light theme changes in `prefs.json`
    // repaint even without incoming Wayland events.
    let backend = conn.backend();
    while !runner.quit {
        if runner.configured {
            let timeout_ms = if runner.animating || runner.state.needs_tick() {
                8
            } else {
                500
            };
            let mut pfds = [
                libc::pollfd {
                    fd: backend.poll_fd().as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: runner.accessibility_wake_read.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            // SAFETY: both stack `pollfd`s reference descriptors owned by
            // `conn` or `runner` for the duration of this call.
            #[allow(unsafe_code)]
            let _ = unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as _, timeout_ms) };
            if pfds[0].revents & libc::POLLIN != 0 {
                let _ = queue.blocking_dispatch(&mut runner);
            } else {
                let _ = queue.dispatch_pending(&mut runner);
            }
            if pfds[1].revents & libc::POLLIN != 0 {
                let mut buf = [0; 128];
                loop {
                    match runner.accessibility_wake_read.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {}
                    }
                }
            }
        } else {
            let _ = queue.blocking_dispatch(&mut runner);
        }
        runner.dispatch_accessibility_actions();
        let now = Instant::now();
        let dt = now.saturating_duration_since(runner.last_tick);
        runner.last_tick = now;
        if runner.animating || runner.state.needs_tick() {
            runner.dispatch_app(AppEvent::Tick(dt));
        }
        runner.poll_theme();
        if runner.dirty && runner.configured {
            runner.draw();
        }
        let _ = conn.flush();
    }
}

impl<S: AppState> CompositorHandler for Runner<S> {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: i32,
    ) {
    }
    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: wl_output::Transform,
    ) {
    }
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {}
    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
}

impl<S: AppState> OutputHandler for Runner<S> {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.out
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl<S: AppState> WindowHandler for Runner<S> {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {
        self.quit = true;
    }
    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &Window,
        cfg: WindowConfigure,
        _: u32,
    ) {
        if let Some(w) = cfg.new_size.0 {
            self.w = w.get();
        }
        if let Some(h) = cfg.new_size.1 {
            self.h = h.get();
        }
        let _ = self.pool.resize((self.w * self.h * 4 * 2) as usize);
        self.configured = true;
        self.dirty = true;
        self.poll_theme();
        self.draw();
    }
}

impl<S: AppState> ShmHandler for Runner<S> {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl<S: AppState + 'static> ProvidesRegistryState for Runner<S> {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.reg
    }
    registry_handlers![OutputState, SeatState];
}

impl<S: AppState + 'static> SeatHandler for Runner<S> {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seats
    }
    fn new_seat(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat) {
        if self.ti.ti.is_none() {
            if let Some(mgr) = &self.ti_mgr {
                let ti = mgr.get_text_input(&seat, qh, ());
                self.ti.attach(ti);
            }
        }
    }
    fn new_capability(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        cap: Capability,
    ) {
        match cap {
            Capability::Touch => {
                let _ = self.seats.get_touch(qh, &seat);
            }
            Capability::Pointer => {
                let _ = self.seats.get_pointer(qh, &seat);
            }
            Capability::Keyboard => {
                let _ = self.seats.get_keyboard(qh, &seat, None);
            }
            _ => {}
        }
    }
    fn remove_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: wl_seat::WlSeat,
        _: Capability,
    ) {
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl<S: AppState> TouchHandler for Runner<S> {
    fn down(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_touch::WlTouch,
        _: u32,
        _: u32,
        _: wl_surface::WlSurface,
        id: i32,
        pos: (f64, f64),
    ) {
        let p = Point::new(pos.0 as i32, pos.1 as i32);
        self.touches.insert(id, p);
        self.dispatch_app(AppEvent::TouchDown { id, pos: p });
    }
    fn motion(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_touch::WlTouch,
        _: u32,
        id: i32,
        pos: (f64, f64),
    ) {
        let p = Point::new(pos.0 as i32, pos.1 as i32);
        self.touches.insert(id, p);
        self.dispatch_app(AppEvent::TouchMove { id, pos: p });
    }
    fn up(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_touch::WlTouch,
        _: u32,
        _: u32,
        id: i32,
    ) {
        let p = self.touches.remove(&id).unwrap_or(Point::ZERO);
        self.dispatch_app(AppEvent::TouchUp { id, pos: p });
    }
    fn shape(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_touch::WlTouch,
        _: i32,
        _: f64,
        _: f64,
    ) {
    }
    fn orientation(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_touch::WlTouch,
        _: i32,
        _: f64,
    ) {
    }
    fn cancel(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_touch::WlTouch) {
        for (id, pos) in std::mem::take(&mut self.touches) {
            self.dispatch_app(AppEvent::TouchCancel { id, pos });
        }
    }
}

impl<S: AppState> PointerHandler for Runner<S> {
    fn pointer_frame(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        for ev in events {
            let p = Point::new(ev.position.0 as i32, ev.position.1 as i32);
            match ev.kind {
                PointerEventKind::Motion { .. } => {
                    self.pointer_pos = p;
                    if self.pointer_down {
                        self.dispatch_app(AppEvent::TouchMove { id: -1, pos: p });
                    } else {
                        self.dispatch_app(AppEvent::PointerMove { pos: p });
                    }
                }
                PointerEventKind::Press { button, .. } => {
                    self.pointer_pos = p;
                    if button == BTN_LEFT {
                        self.pointer_down = true;
                        self.dispatch_app(AppEvent::TouchDown { id: -1, pos: p });
                    } else {
                        self.dispatch_app(AppEvent::PointerButton {
                            button,
                            pressed: true,
                            pos: p,
                        });
                    }
                }
                PointerEventKind::Release { button, .. } => {
                    self.pointer_pos = p;
                    if button == BTN_LEFT {
                        self.pointer_down = false;
                        self.dispatch_app(AppEvent::TouchUp { id: -1, pos: p });
                    } else {
                        self.dispatch_app(AppEvent::PointerButton {
                            button,
                            pressed: false,
                            pos: p,
                        });
                    }
                }
                PointerEventKind::Axis {
                    horizontal,
                    vertical,
                    ..
                } => {
                    self.dispatch_app(AppEvent::Scroll {
                        dx: horizontal.absolute as f32,
                        dy: vertical.absolute as f32,
                    });
                }
                _ => {}
            }
        }
    }
}

impl<S: AppState> KeyboardHandler for Runner<S> {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: &wl_surface::WlSurface,
        _: u32,
        _: &[u32],
        _: &[Keysym],
    ) {
        self.window_focused = true;
        if let Some(accessibility) = self.accessibility.as_mut() {
            accessibility.update_window_focus_state(true);
        }
    }
    fn leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: &wl_surface::WlSurface,
        _: u32,
    ) {
        self.window_focused = false;
        if let Some(accessibility) = self.accessibility.as_mut() {
            accessibility.update_window_focus_state(false);
        }
    }
    fn press_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        event: KeyEvent,
    ) {
        // Keep the Android system Back affordance semantic and separate from
        // keyboard Escape, even when the XKB keymap leaves KEY_BACK unmapped.
        if is_system_back(event.raw_code, event.keysym.raw()) {
            self.dispatch_app(AppEvent::Back);
        } else {
            self.dispatch_app(AppEvent::Key {
                keysym: event.keysym.raw(),
                utf8: event.utf8,
            });
        }
    }
    fn release_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        _: KeyEvent,
    ) {
    }
    fn update_modifiers(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        _: Modifiers,
        _: u32,
    ) {
    }
}

#[cfg(test)]
mod input_tests {
    use super::is_system_back;

    #[test]
    fn system_back_is_distinct_from_escape() {
        assert!(is_system_back(158, 0));
        assert!(is_system_back(0, 0x1008_ff26));
        assert!(!is_system_back(1, 0xff1b));
        assert!(!is_system_back(0, 0x61));
    }
}

impl<S: AppState> Dispatch<ZwpTextInputManagerV3, ()> for Runner<S> {
    fn event(
        _: &mut Self,
        _: &ZwpTextInputManagerV3,
        _: wayland_protocols::wp::text_input::zv3::client::zwp_text_input_manager_v3::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl<S: AppState> Dispatch<ZwpTextInputV3, ()> for Runner<S> {
    fn event(
        state: &mut Self,
        _: &ZwpTextInputV3,
        event: TiEvent,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            TiEvent::Enter { .. } => {
                state.ti_focused = true;
                state.ti.resync_if_active();
            }
            TiEvent::Leave { .. } => {
                state.ti_focused = false;
            }
            TiEvent::CommitString { text } => {
                state.ti.pending_commit = text;
            }
            TiEvent::DeleteSurroundingText { before_length, .. } => {
                state.ti.pending_delete_before = before_length;
            }
            TiEvent::Done { .. } => {
                let del = std::mem::take(&mut state.ti.pending_delete_before);
                let commit = state.ti.pending_commit.take();
                if del > 0 {
                    state.dispatch_app(AppEvent::TextBackspace(del as usize));
                }
                if let Some(txt) = commit {
                    if !txt.is_empty() {
                        state.dispatch_app(AppEvent::TextCommit(txt));
                    }
                }
            }
            _ => {}
        }
    }
}

delegate_compositor!(@<S: AppState + 'static> Runner<S>);
delegate_output!(@<S: AppState + 'static> Runner<S>);
delegate_shm!(@<S: AppState + 'static> Runner<S>);
delegate_seat!(@<S: AppState + 'static> Runner<S>);
delegate_touch!(@<S: AppState + 'static> Runner<S>);
delegate_pointer!(@<S: AppState + 'static> Runner<S>);
delegate_keyboard!(@<S: AppState + 'static> Runner<S>);
delegate_xdg_shell!(@<S: AppState + 'static> Runner<S>);
delegate_xdg_window!(@<S: AppState + 'static> Runner<S>);
delegate_registry!(@<S: AppState + 'static> Runner<S>);
