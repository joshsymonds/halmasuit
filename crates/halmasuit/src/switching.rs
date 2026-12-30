//! A parked login keeps its original broker episode, socket and surfaces.
//! A desktop change within a login never creates or destroys a PAM session.
use std::collections::HashMap;

use smithay::backend::renderer::utils::with_renderer_surface_state;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::wayland::compositor::with_states;

use crate::{
    ActiveSession, HalmasuitState, Resource, SessionState, SurfaceLogin, ToplevelSurface,
    WlSurface, surface_session, swap_gate::SwapAction,
};

#[derive(Default)]
pub struct Switching {
    pub parked: HashMap<usize, ActiveSession>,
    pub multiple_desktops: bool,
    pub fast_users: bool,
    #[cfg(feature = "seat-lab")]
    pub playback: crate::playback::Playback,
    pub lock: crate::system_lock::SystemLock,
}

impl Switching {
    /// A parked login cannot receive input. An authentication attempt
    /// identifies the exact original episode, even after UID reuse.
    pub fn restore(&mut self, seat: &mut SessionState, id: usize) -> bool {
        if seat.is_some()
            || !self
                .parked
                .get(&id)
                .is_some_and(|login| login.swap.swapped() && !login.orphaned)
        {
            return false;
        }
        let Some(login) = self.parked.remove(&id) else {
            return false;
        };
        *seat = SessionState::Starting(login);
        true
    }

    pub fn configured() -> Self {
        let enabled = |name| std::env::var_os(name).is_some_and(|v| v == "1");
        let mut switching = Self {
            multiple_desktops: enabled("HALMASUIT_MULTIPLE_DESKTOPS"),
            fast_users: enabled("HALMASUIT_FAST_USER_SWITCHING"),
            ..Self::default()
        };
        switching.lock.enabled = enabled("HALMASUIT_SYSTEM_LOCK");
        switching
    }
}

pub fn mapped(root: &ToplevelSurface) -> bool {
    root.alive()
        && with_renderer_surface_state(root.wl_surface(), |state| {
            state
                .buffer_size()
                .is_some_and(|size| size.w > 0 && size.h > 0)
        })
        .unwrap_or(false)
}

pub fn activate(root: &ToplevelSurface, active: bool) {
    if !root.alive() {
        return;
    }
    root.with_pending_state(|state| {
        if active {
            state.states.set(xdg_toplevel::State::Activated);
        } else {
            state.states.unset(xdg_toplevel::State::Activated);
        }
    });
    root.send_pending_configure();
}

impl HalmasuitState {
    pub(super) fn orphaned_parked(&self) -> bool {
        self.switching.parked.values().any(|login| login.orphaned)
    }

    /// A first frame can finish after wake or VT reacquisition. A login
    /// started before the interruption must still reauthenticate.
    pub(super) fn promotion_interrupted(&mut self) -> bool {
        #[cfg(feature = "seat-lab")]
        {
            let interrupted = self.switching.playback.interrupted.take();
            if self.media_seat_away()
                || matches!(&self.session, SessionState::Visible(login) if interrupted == Some(login.connection))
            {
                return true;
            }
        }
        self.switching.lock.sleeping
    }

    pub(super) fn park_login(&mut self) {
        if !self.switching.lock.enabled && !self.foreground_toplevel.as_ref().is_some_and(mapped) {
            return;
        }
        self.park_for_absence();
    }

    // Sleep and VT loss must also cover an unmapped desktop.
    pub(super) fn park_for_absence(&mut self) {
        if !(self.switching.fast_users || self.switching.lock.enabled)
            || self.shutting_down
            || self.should_exit
            || !matches!(&self.session, SessionState::Visible(login) if !login.orphaned)
        {
            return;
        }
        let SessionState::Visible(mut active) = std::mem::take(&mut self.session) else {
            return;
        };
        active.pending = self.foreground_toplevel.take();
        if let Some(root) = &active.pending {
            activate(root, false);
        }
        if self.switching.lock.enabled {
            self.switching.lock.begin(active.connection);
        }
        tracing::info!(login = active.connection, "session parked");
        self.switching.parked.insert(active.connection, active);
        self.apply_swap_action(SwapAction::Revert);
    }

    /// The id comes only from a fresh authenticated episode. Retain the
    /// original gate (both keys already arrived), never a stale screenshot.
    pub(super) fn resume_login(&mut self, id: usize) {
        if self.shutting_down
            || self.should_exit
            || self.session.is_some()
            || self.switching.lock.pending()
        {
            return;
        }
        if !self.switching.restore(&mut self.session, id) {
            // Logout raced the final PAM reply. That greeter has received
            // success and may already be exiting. Give the seat a fresh
            // greeter without starting a replacement login on its behalf.
            self.retire_greeter();
            self.apply_swap_action(SwapAction::Revert);
            return;
        }
        tracing::info!(login = id, "resuming session");
        self.apply_swap_action(SwapAction::Swap);
    }

    pub(super) fn forget_parked(&mut self, id: usize) {
        if let Some(login) = self.switching.parked.remove(&id) {
            self.revoke_login_clients(id);
            let locked_owner = self.switching.lock.owner == Some(id);
            if locked_owner {
                self.switching.lock.end();
            }
            // A quarantined parked login needs a new greeter only after
            // its broker episode ends. A locked owner also drops its hint.
            if (locked_owner || login.orphaned)
                && self.session.is_none()
                && !self.shutting_down
                && !self.should_exit
            {
                self.retire_greeter();
                self.apply_swap_action(SwapAction::Revert);
            }
        }
    }

    fn revoke_login_clients(&self, id: usize) {
        let backend = self.display_handle.backend_handle();
        let mut clients = Vec::new();
        backend.with_all_clients(|client| clients.push(client));
        for client in clients {
            if backend.get_client_data(client.clone()).is_ok_and(|data| {
                data.downcast_ref::<crate::ClientState>()
                    .is_some_and(|c| c.session_connection == Some(id))
            }) {
                backend.kill_client(client, crate::DisconnectReason::ConnectionClosed);
            }
        }
    }

    /// Only a mapped toplevel from a separate compositor connection is
    /// eligible. Buffer commits from the background never select it.
    pub(super) fn register_desktop(&mut self, surface: &WlSurface) {
        if !self.switching.multiple_desktops
            || self
                .foreground_toplevel
                .as_ref()
                .is_some_and(|t| t.wl_surface() == surface)
        {
            return;
        }
        let SessionState::Visible(login) = &mut self.session else {
            return;
        };
        if login.orphaned
            || surface_session(surface) != Some(login.connection)
            || login
                .desktops
                .roots()
                .iter()
                .any(|r| r.wl_surface().id().same_client_as(&surface.id()))
        {
            return;
        }
        if let Some(root) = self
            .xdg_shell_state
            .toplevel_surfaces()
            .iter()
            .find(|t| t.wl_surface() == surface && mapped(t))
        {
            with_states(surface, |s| {
                s.data_map
                    .insert_if_missing(|| SurfaceLogin(login.connection))
            });
            login.desktops.register(root.clone());
            tracing::info!(login = login.connection, "additional desktop ready");
        }
    }

    pub(super) fn next_desktop(&mut self, id: usize, uid: u32) -> bool {
        let SessionState::Visible(login) = &self.session else {
            return false;
        };
        if self.shutting_down || self.should_exit || login.orphaned || login.admit(uid) != Some(id)
        {
            return false;
        }
        let Some(next) = self
            .foreground_toplevel
            .as_ref()
            .and_then(|root| login.desktops.next(root))
            .filter(|root| mapped(root))
            .cloned()
        else {
            return false;
        };
        self.show_desktop(&next);
        true
    }

    fn show_desktop(&mut self, next: &ToplevelSurface) {
        self.clear_scene_input();
        if let Some(old) = self.foreground_toplevel.replace(next.clone()) {
            activate(&old, false);
        }
        activate(next, true);
        let root = next.wl_surface();
        for output in &self.outputs {
            output.enter(root);
        }
        self.desktop.update_session_heads(root, &self.outputs);
        self.switch_layers();
        self.set_keyboard_focus(Some(root.clone()));
        self.frame_pending = true;
        tracing::info!("desktop switched");
    }

    pub(super) fn desktop_destroyed(&mut self, root: &ToplevelSurface, id: usize) {
        if let Some(login) = self.switching.parked.get_mut(&id) {
            if !login.orphaned && login.desktops.remove(root) {
                self.orphan_parked(id);
            } else if login.pending.as_ref() == Some(root) {
                login.pending = login.desktops.primary().cloned();
            }
        } else if let SessionState::Visible(login) = &mut self.session
            && login.connection == id
            && !login.orphaned
        {
            if login.desktops.remove(root) {
                self.orphan_primary(id);
            } else if self.foreground_toplevel.as_ref() == Some(root)
                && let Some(primary) = login.desktops.primary().cloned()
            {
                self.show_desktop(&primary);
            }
        }
    }

    /// A vanished primary is no longer a usable desktop, but its PAM
    /// session still belongs to the broker. Close its Wayland side and
    /// reserve the seat until SessionEnded confirms broker teardown.
    fn orphan_primary(&mut self, id: usize) {
        let SessionState::Visible(login) = &mut self.session else {
            return;
        };
        login.endpoint = None;
        login.orphaned = true;
        tracing::warn!(
            login = id,
            "primary desktop lost; awaiting broker session end"
        );
        #[cfg(feature = "seat-lab")]
        self.retire_playback(false);
        self.clear_scene_input();
        self.set_keyboard_focus(None);
        self.foreground_toplevel = None;
        self.switch_layers();
        if let Some(backend) = &mut self.drm_backend {
            backend.retire_wallpaper_feed();
            backend.set_wallpaper_phase(crate::wallpaper::Phase::Greeter);
            if let Err(e) = backend.render_layer_elements(None, crate::HALMASUIT_BRAND_CLEAR) {
                tracing::warn!(error = %e, "render on primary loss failed");
            }
        }
        self.revoke_login_clients(id);
    }

    fn orphan_parked(&mut self, id: usize) {
        let Some(login) = self.switching.parked.get_mut(&id) else {
            return;
        };
        login.endpoint = None;
        login.pending = None;
        login.orphaned = true;
        tracing::warn!(
            login = id,
            "parked primary lost; awaiting broker session end"
        );
        #[cfg(feature = "seat-lab")]
        self.retire_playback(false);
        self.retire_greeter();
        self.clear_scene_input();
        self.set_keyboard_focus(None);
        self.switch_layers();
        if let Some(backend) = &mut self.drm_backend {
            backend.set_wallpaper_phase(crate::wallpaper::Phase::Greeter);
            if let Err(e) = backend.render_layer_elements(None, crate::HALMASUIT_BRAND_CLEAR) {
                tracing::warn!(error = %e, "render on parked primary loss failed");
            }
        }
        self.revoke_login_clients(id);
    }
}
