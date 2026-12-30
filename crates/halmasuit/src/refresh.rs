//! Per-root refresh preferences and confirmed scanout state. Only the
//! selected desktop can influence policy, never the mode or routing.
use crate::HalmasuitState;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
};
use smithay::wayland::compositor::with_states;
use std::cell::RefCell;
use std::collections::BTreeSet;

mod protocol {
    use smithay::reexports::wayland_server;
    use wayland_server::protocol::wl_surface;
    pub mod __interfaces {
        use smithay::reexports::wayland_server::backend as wayland_backend;
        use smithay::reexports::wayland_server::protocol::__interfaces::{
            WL_SURFACE_INTERFACE, wl_surface_interface,
        };
        wayland_scanner::generate_interfaces!("refresh.xml");
    }
    use self::__interfaces::HALMASUIT_REFRESH_V1_INTERFACE;
    wayland_scanner::generate_server_code!("refresh.xml");
}

use protocol::halmasuit_refresh_v1::{HalmasuitRefreshV1 as Observer, Request};

pub fn register(display: &DisplayHandle) {
    display.create_global::<HalmasuitState, Observer, ()>(2, ());
}

impl GlobalDispatch<Observer, ()> for HalmasuitState {
    fn bind(
        state: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<Observer>,
        (): &(),
        init: &mut DataInit<'_, Self>,
    ) {
        let observer = init.init(resource, ());
        if observer.version() >= 2
            && let Some(minor) = state
                .drm_backend
                .as_ref()
                .and_then(crate::drm::DrmBackend::scanout_card)
        {
            observer.scanout_card(minor);
        }
    }
}

// An old desktop could only signal fullscreen. New desktops start
// fixed on every connector, including when replacing another observer.
#[derive(Default)]
struct Preferences(BTreeSet<String>);

impl Preferences {
    fn update(&mut self, connector: String, enabled: u32) -> bool {
        match enabled {
            1 => self.0.insert(connector),
            0 => self.0.remove(&connector),
            _ => false,
        }
    }

    fn allows(&self, version: u32, connector: &str) -> bool {
        version == 1 || self.0.contains(connector)
    }
}

struct Watch {
    observer: Observer,
    preferences: Preferences,
}

type Subscription = RefCell<Option<Watch>>;

fn current(
    root: &WlSurface,
    observer: &Observer,
    update: impl FnOnce(&mut Option<Watch>) -> bool,
) -> bool {
    with_states(root, |s| {
        let Some(sub) = s.data_map.get::<Subscription>() else {
            return false;
        };
        let mut watch = sub.borrow_mut();
        if watch.as_ref().is_some_and(|w| w.observer == *observer) {
            update(&mut watch)
        } else {
            false
        }
    })
}

impl Dispatch<Observer, ()> for HalmasuitState {
    fn request(
        state: &mut Self,
        _: &Client,
        resource: &Observer,
        request: Request,
        (): &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        match request {
            Request::Watch { root } => {
                with_states(&root, |s| {
                    s.data_map
                        .get_or_insert(Subscription::default)
                        .replace(Some(Watch {
                            observer: resource.clone(),
                            preferences: Preferences::default(),
                        }));
                });
                if state.is_refresh_root(&root) {
                    state.select_refresh_observer();
                    state.refresh_preference_changed();
                }
            }
            Request::PreferVrr {
                root,
                connector,
                enabled,
            } => {
                if !state
                    .outputs
                    .iter()
                    .any(|output| output.name() == connector)
                {
                    return;
                }
                let changed = current(&root, resource, |watch| {
                    watch
                        .as_mut()
                        .is_some_and(|w| w.preferences.update(connector, enabled))
                });
                if changed && state.is_refresh_root(&root) {
                    state.refresh_preference_changed();
                }
            }
            Request::Destroy => {
                let Some(top) = &state.foreground_toplevel else {
                    return;
                };
                if current(top.wl_surface(), resource, |watch| watch.take().is_some()) {
                    state.select_refresh_observer();
                    state.refresh_preference_changed();
                }
            }
        }
    }
}

impl HalmasuitState {
    fn is_refresh_root(&self, root: &WlSurface) -> bool {
        self.foreground_toplevel
            .as_ref()
            .is_some_and(|top| top.wl_surface() == root)
    }

    fn refresh_preference_changed(&mut self) {
        let appearance = self.hosted_appearance();
        self.apply_refresh_policy(appearance.as_ref());
        self.frame_pending = true;
    }

    pub(super) fn apply_refresh_policy(
        &mut self,
        appearance: Option<&crate::wallpaper::Appearance>,
    ) {
        let Some(drm) = &mut self.drm_backend else {
            return;
        };
        let (Some(top), Some(appearance)) = (&self.foreground_toplevel, appearance) else {
            drm.clear_vrr();
            return;
        };
        with_states(top.wl_surface(), |s| {
            let watch = s.data_map.get::<Subscription>().map(RefCell::borrow);
            let active = watch
                .as_deref()
                .and_then(Option::as_ref)
                .filter(|w| w.observer.is_alive());
            drm.update_vrr(|name| {
                appearance.fullscreen_on(name)
                    && active.is_some_and(|w| w.preferences.allows(w.observer.version(), name))
            });
        });
    }

    pub(super) fn select_refresh_observer(&mut self) {
        let observer = self.foreground_toplevel.as_ref().and_then(|top| {
            if !self.active_surface(top.wl_surface()) {
                return None;
            }
            with_states(top.wl_surface(), |s| {
                let watch = s.data_map.get::<Subscription>()?.borrow();
                let observer = &watch.as_ref()?.observer;
                observer.is_alive().then(|| observer.clone())
            })
        });
        if let Some(drm) = &mut self.drm_backend {
            drm.observe_refresh(observer.map(Listener));
        }
    }
}

#[derive(PartialEq, Eq)]
pub struct Listener(Observer);

impl Listener {
    pub fn status(&self, name: String, supported: bool, enabled: bool) {
        if self.0.is_alive() {
            self.0
                .status(name, u32::from(supported), u32::from(enabled));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Preferences;

    #[test]
    fn only_legacy_observers_default_to_fullscreen_vrr() {
        let prefs = Preferences::default();
        assert!(prefs.allows(1, "DP-2"));
        assert!(!prefs.allows(2, "DP-2"));
    }

    #[test]
    fn preferences_are_per_connector_and_ignore_invalid_or_repeated_updates() {
        let mut prefs = Preferences::default();
        assert!(prefs.update("DP-3".into(), 1));
        assert!(!prefs.update("DP-3".into(), 1));
        assert!(!prefs.update("DP-3".into(), 2));
        assert!(prefs.allows(2, "DP-3"));
        assert!(!prefs.allows(2, "DP-2"));
        assert!(prefs.update("DP-2".into(), 1));
        assert!(prefs.update("DP-3".into(), 0));
        assert!(!prefs.allows(2, "DP-3"));
        assert!(prefs.allows(2, "DP-2"));
    }
}
