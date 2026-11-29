//! Session calloop event loop and shell input-method bridge polling.

use std::sync::Arc;
use std::time::{Duration, Instant};

use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::calloop::{EventLoop, Interest, Mode, PostAction};
use smithay::reexports::wayland_server::Display;
use smithay::wayland::socket::ListeningSocketSource;

use crate::runtime::frame_io::{dump_frame_if_triggered, minute_of_day};
use crate::state::{De, DeClientState};

use super::Run;

/// Run the session event loop until `run.duration` elapses (session mode:
/// no duration → run until killed).
#[allow(unsafe_code)] // wayland-server's dispatch_clients is an unsafe FFI call
#[allow(clippy::too_many_lines)] // source registration order is the documentation
pub fn event_loop(mut run: Run, display: Display<De>, print_stats: bool) -> Result<u8, String> {
    let mut event_loop: EventLoop<Run> =
        EventLoop::try_new().map_err(|e| format!("event loop: {e}"))?;
    let handle = event_loop.handle();
    if let Ok(mut tree) = run.accessibility_tree.lock() {
        *tree = Some(crate::runtime::accessibility::shell_tree(&run.de));
    }
    let (accessibility_tx, accessibility_rx) = smithay::reexports::calloop::channel::channel::<
        crate::runtime::accessibility::ShellActionRequest,
    >();
    run.accessibility = Some(accesskit_unix::Adapter::new(
        crate::runtime::accessibility::InitialShellTree(Arc::clone(&run.accessibility_tree)),
        crate::runtime::accessibility::ShellActionHandler(accessibility_tx),
        crate::runtime::accessibility::ShellDeactivation,
    ));
    run.sync_accessibility();
    handle
        .insert_source(accessibility_rx, |event, (), run: &mut Run| {
            if let smithay::reexports::calloop::channel::Event::Msg(request) = event {
                run.de
                    .home_accessibility_action(request.target, request.action);
                run.de
                    .drawer_accessibility_action(request.target, request.action, request.data);
                run.de
                    .quick_settings_accessibility_action(request.target, request.action);
                run.pump();
            }
        })
        .map_err(|e| format!("accessibility source: {e}"))?;
    crate::protocols::xwayland::init(&display.handle(), &handle);

    let (auth_tx, auth_rx) =
        smithay::reexports::calloop::channel::channel::<crate::lock_ui::AuthVerifyResult>();
    run.de.lock.auth_tx = Some(auth_tx);
    handle
        .insert_source(auth_rx, |event, (), run: &mut Run| {
            if let smithay::reexports::calloop::channel::Event::Msg(res) = event {
                run.de.finish_pin_verify(res);
                run.pump();
            }
        })
        .map_err(|e| format!("auth channel source: {e}"))?;

    let (status_tx, status_rx) = smithay::reexports::calloop::channel::channel::<(
        de_api::services::BatteryState,
        de_api::services::PrivacyState,
    )>();
    handle
        .insert_source(status_rx, |event, (), run: &mut Run| {
            if let smithay::reexports::calloop::channel::Event::Msg((bat, priv_st)) = event {
                if run.de.cached_battery != bat || run.de.cached_privacy != priv_st {
                    run.de.cached_battery = bat;
                    run.de.cached_privacy = priv_st;
                    run.de.meta_cache = None;
                    run.de.shell_dirty = true;
                    run.de.needs_present = true;
                    run.pump();
                }
            }
        })
        .map_err(|e| format!("status channel source: {e}"))?;
    let _ = std::thread::Builder::new()
        .name("rabbiz-status-poll".into())
        .spawn(move || loop {
            let bat = de_system::upower::poll_battery();
            let priv_st = de_system::privacy::poll_privacy();
            if status_tx.send((bat, priv_st)).is_err() {
                break;
            }
            std::thread::sleep(Duration::from_secs(2));
        });

    // Wayland client socket: fixed name `wayland-0` (§7.20), falling back to an
    // auto-assigned socket name in virtual mode when `wayland-0` is already bound.
    let socket = match ListeningSocketSource::with_name("wayland-0") {
        Ok(s) => s,
        Err(_) if run.de.compositor.is_none() => {
            ListeningSocketSource::new_auto().map_err(|e| format!("wayland socket: {e:?}"))?
        }
        Err(e) => return Err(format!("wayland socket: {e:?}")),
    };
    let socket_name = socket.socket_name().to_string_lossy().into_owned();
    run.de.socket_name = Some(socket_name.clone());
    handle
        .insert_source(socket, |stream, (), run: &mut Run| {
            let state = Arc::new(DeClientState::default());
            match run.de.display_handle.insert_client(stream, state.clone()) {
                Ok(client) => crate::privileged::identify(&run.de.display_handle, &client, &state),
                Err(err) => eprintln!("insert_client: {err}"),
            }
        })
        .map_err(|e| format!("socket source: {e}"))?;

    // Client dispatch source.
    handle
        .insert_source(
            Generic::new(display, Interest::READ, Mode::Level),
            |_, display, run: &mut Run| {
                profiling_scope_display_dispatch();
                unsafe {
                    if let Err(e) = display.get_mut().dispatch_clients(&mut run.de) {
                        eprintln!("rabbiz-de: dispatch_clients: {e}");
                    }
                }
                // Events we queued during dispatch (registry globals,
                // configures, frame callbacks) only reach the client after
                // an explicit flush — without this clients stall after
                // wl_display.sync.
                if let Err(e) = run.de.display_handle.flush_clients() {
                    eprintln!("flush_clients: {e}");
                }
                run.pump();
                Ok(PostAction::Continue)
            },
        )
        .map_err(|e| format!("display source: {e}"))?;

    // libseat notifier + libinput (hardware DRM session only).
    if let Some(seat) = run.de.seat_notifier.take() {
        handle
            .insert_source(seat, |_, (), _: &mut Run| {})
            .map_err(|e| format!("seat source: {e}"))?;
    }
    if let Some(session) = run.de.session.as_ref() {
        let libinput = de_backend::libinput::init(session, &run.de.seat_name);
        handle
            .insert_source(libinput, |event, (), run: &mut Run| {
                run.de.process_input_event(event);
                run.pump();
            })
            .map_err(|e| format!("libinput source: {e}"))?;
    }

    // Gesture holds must work without manufactured touch motion.
    handle
        .insert_source(Timer::immediate(), |_, (), run: &mut Run| {
            run.de.tick_gestures();
            if run.de.needs_present {
                run.pump();
            }
            TimeoutAction::ToDuration(Duration::from_millis(if run.de.gestures.active() {
                16
            } else {
                100
            }))
        })
        .map_err(|e| format!("gesture timer: {e}"))?;

    // Accelerometer -> auto-rotate (the poll rate-limits itself to ~5 Hz).
    handle
        .insert_source(Timer::immediate(), |_, (), run: &mut Run| {
            run.de.poll_orientation();
            run.de.media_tick(Instant::now());
            if run.de.needs_present {
                run.pump();
            }
            TimeoutAction::ToDuration(Duration::from_millis(100))
        })
        .map_err(|e| format!("orientation timer: {e}"))?;

    // Clock tick — re-raster the shell frame each minute.
    let timer = Timer::immediate();
    handle
        .insert_source(timer, |_, (), run: &mut Run| {
            if run.de.shell_minute != minute_of_day() {
                run.de.needs_present = true;
                run.pump();
            }
            TimeoutAction::ToDuration(Duration::from_secs(30))
        })
        .map_err(|e| format!("timer source: {e}"))?;

    // Frame dump trigger: touch `$XDG_RUNTIME_DIR/rabbiz-de.shot` → the next
    // tick writes the composited shell frame to `rabbiz-de-shot.ppm`. Device
    // debug path — clients use `zwlr_screencopy_manager_v1` (shm only, so
    // dmabuf/EGL content is not captured there either).
    let shot_timer = Timer::immediate();
    handle
        .insert_source(shot_timer, |_, (), run: &mut Run| {
            dump_frame_if_triggered(&run.de);
            run.de.check_osk();
            poll_shell_im_bridge(&mut run.de);
            run.de.poll_ctl_ipc();
            run.de.poll_emu_server();
            run.de.poll_mock_system();
            run.de.poll_panels();
            run.de.poll_power();
            run.de.poll_recents_backdrop();
            if run.de.needs_present {
                run.pump();
            }
            TimeoutAction::ToDuration(Duration::from_millis(500))
        })
        .map_err(|e| format!("shot timer source: {e}"))?;

    // DRM vblank source (hardware mode) or 16 ms frame/IPC timer (virtual mode).
    if let Some(setup) = run.de.setup.as_mut() {
        let notifier = setup.notifier.take().ok_or("drm notifier consumed")?;
        handle
            .insert_source(notifier, |event, _meta, run: &mut Run| {
                if let smithay::backend::drm::DrmEvent::VBlank(_) = event {
                    run.on_vblank();
                }
            })
            .map_err(|e| format!("drm source: {e}"))?;
    }
    if run.de.compositor.is_none() {
        handle
            .insert_source(Timer::immediate(), |_, (), run: &mut Run| {
                run.de.poll_ctl_ipc();
                run.de.poll_emu_server();
                run.de.poll_mock_system();
                if run.motion_wake_at().is_some() {
                    run.de.needs_present = true;
                }
                if run.de.needs_present {
                    run.pump();
                }
                TimeoutAction::ToDuration(Duration::from_millis(2))
            })
            .map_err(|e| format!("virtual frame timer: {e}"))?;
    }

    let deadline = run.duration.map(|d| Instant::now() + d);
    // Kick off the first frame.
    run.present()?;
    let sock = run.de.shell_im.sock_path().cloned();
    let kb_exec = de_config::keyboards::resolve_active_keyboard(run.de.app_prefs.prefs()).exec;
    match crate::osk::spawn(
        &mut run.de.display_handle,
        &socket_name,
        &kb_exec,
        sock.as_deref(),
        run.de.hw_keyboard,
    ) {
        Ok(child) => {
            run.de.osk_spawned_at = Some(Instant::now());
            run.de.osk = Some(child);
        }
        Err(error) => {
            eprintln!("rabbiz-de: could not start the session OSK: {error}");
            run.de.osk_respawn_at = Some(Instant::now() + Duration::from_secs(30));
        }
    }

    loop {
        let wait = [deadline, run.motion_wake_at()]
            .into_iter()
            .flatten()
            .min()
            .map(|d| d.saturating_duration_since(Instant::now()));
        event_loop
            .dispatch(wait, &mut run)
            .map_err(|e| format!("dispatch: {e}"))?;
        poll_shell_im_bridge(&mut run.de);
        run.de.poll_ctl_ipc();
        run.de.poll_emu_server();
        run.de.poll_mock_system();
        if run.de.needs_present {
            run.pump();
        }
        if !run.de.running.load(std::sync::atomic::Ordering::Relaxed) {
            break;
        }
        if deadline.is_some_and(|d| Instant::now() >= d) {
            break;
        }
        if run.motion_wake_at().is_some_and(|d| Instant::now() >= d) {
            if run.de.foreground == crate::state::Foreground::Shell
                && run.de.nav.current == de_ui::nav::Screen::Search
            {
                run.de.shell_dirty = true;
            }
            run.de.needs_present = true;
            run.pump();
        }
    }
    run.finish(print_stats);
    Ok(0)
}

#[inline]
fn profiling_scope_display_dispatch() {}

pub(super) fn run_de_shell_im_wake(run: &Run) -> bool {
    run.de.shell_im.is_shown()
}

fn poll_shell_im_bridge(de: &mut De) {
    let want_visible = de.foreground == crate::state::Foreground::Shell
        && !de.locked()
        && !de.sleeping()
        && matches!(
            de.nav.current,
            de_ui::nav::Screen::Search | de_ui::nav::Screen::Drawer
        );
    if !want_visible && de.shell_im.is_shown() {
        de.shell_im.set_visible(false);
    }
    let events = de.shell_im.poll();
    for event in events {
        if !want_visible {
            continue;
        }
        match event {
            crate::osk::ShellImEvent::Commit(text) => {
                de.navigation.search_query.push_str(&text);
                de.navigation.drawer_scroll = 0;
                de.shell_dirty = true;
                de.needs_present = true;
            }
            crate::osk::ShellImEvent::Backspace => {
                de.navigation.search_query.pop();
                de.navigation.drawer_scroll = 0;
                de.shell_dirty = true;
                de.needs_present = true;
            }
            crate::osk::ShellImEvent::Enter => {
                de.shell_im.set_visible(false);
                if de.nav.current == de_ui::nav::Screen::Search {
                    let query = de.navigation.search_query.clone();
                    if !query.trim().is_empty() {
                        de.open_web_search(&query);
                    }
                }
                de.needs_present = true;
            }
        }
    }
}
