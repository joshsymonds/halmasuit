//! Read-only feedback for the active hosted root. The client never
//! supplies a connector ID, mode, or a request to change hardware.
use crate::HalmasuitState;
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
};
use smithay::wayland::compositor::with_states;
use std::cell::RefCell;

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
    display.create_global::<HalmasuitState, Observer, ()>(1, ());
}

impl GlobalDispatch<Observer, ()> for HalmasuitState {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<Observer>,
        (): &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(resource, ());
    }
}

#[derive(Default)]
struct Subscription(RefCell<Option<Observer>>);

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
        if let Request::Watch { root } = request {
            with_states(&root, |s| {
                s.data_map
                    .get_or_insert(Subscription::default)
                    .0
                    .replace(Some(resource.clone()));
            });
            if state
                .foreground_toplevel
                .as_ref()
                .is_some_and(|t| t.wl_surface() == &root)
            {
                state.select_refresh_observer();
            }
        }
    }
}

impl HalmasuitState {
    pub(super) fn select_refresh_observer(&mut self) {
        let observer = self.foreground_toplevel.as_ref().and_then(|top| {
            if !self.active_surface(top.wl_surface()) {
                return None;
            }
            with_states(top.wl_surface(), |s| {
                s.data_map.get::<Subscription>()?.0.borrow().clone()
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
