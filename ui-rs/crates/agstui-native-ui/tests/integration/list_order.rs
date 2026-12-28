//! Delay only the chosen FD 3 reply. Page, follow and focus requests
//! continue on the same multiplexed relay while the keys are dispatched.
use agentstudio_test_support::ManualLinkClock;
use opentui::app::{App, AppProxy};
use std::{
    io::Write,
    os::unix::net::UnixStream,
    sync::{Arc, Mutex},
};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Order {
    ListsFirst,
    KeysFirst,
}

struct ListArrived;
#[derive(Default)]
struct State {
    arrived: bool,
    released: bool,
    frames: Vec<Vec<u8>>,
    writer: Option<UnixStream>,
    held_tool: Option<&'static str>,
}

#[derive(Clone)]
pub struct ListGate {
    state: Arc<Mutex<State>>,
    name: &'static str,
    proxy: AppProxy,
    pub order: Order,
}
impl ListGate {
    pub fn page_after_follow(app: &App) -> Self {
        let mut gate = Self::new(app, Order::KeysFirst, false, None);
        gate.name = "session_read_page";
        gate
    }

    pub fn new(app: &App, order: Order, home: bool, timeout: Option<Arc<ManualLinkClock>>) -> Self {
        app.on_message(move |cx, _: &ListArrived| {
            if order == Order::ListsFirst
                && let Some(clock) = &timeout
            {
                clock.advance(agstui_driving_core::METADATA_CALL_BUDGET);
            }
            cx.app().request_redraw();
        });
        Self {
            state: Default::default(),
            name: if home {
                "session_start_options"
            } else {
                "session_capabilities"
            },
            proxy: app.proxy(),
            order,
        }
    }
    pub fn arrived(&self) -> bool {
        self.state.lock().unwrap().arrived
    }
    pub fn ready(&self, ui: &opencode_tui::Tui) -> bool {
        self.arrived()
            && (self.order == Order::KeysFirst
                || (ui.local.catalog_ready()
                    && ui.local.agent().is_some()
                    && ui.local.current().is_some()))
    }
    pub fn reply(&self, relay: &mut UnixStream, name: &str, frame: Option<Vec<u8>>) -> bool {
        let mut state = self.state.lock().unwrap();
        if name == state.held_tool.unwrap_or(self.name) {
            if !state.arrived {
                state.arrived = true;
                let _ = self.proxy.send(ListArrived);
            }
            if (state.held_tool.is_some() || self.order == Order::KeysFirst) && !state.released {
                if let Some(bytes) = frame {
                    state.writer = Some(relay.try_clone().unwrap());
                    state.frames.push(bytes);
                }
                return true;
            }
        }
        frame.is_none_or(|data| relay.write_all(&data).is_ok())
    }
    pub fn hold_next(&self, tool: &'static str) {
        let mut state = self.state.lock().unwrap();
        assert!(state.released && state.frames.is_empty());
        state.held_tool = Some(tool);
        state.arrived = false;
        state.released = false;
    }
    pub fn release(&self) {
        assert!(self.arrived(), "the send must exercise a pending list");
        self.allow_reply();
    }
    pub fn allow_reply(&self) {
        let mut state = self.state.lock().unwrap();
        if state.released {
            return;
        }
        state.released = true;
        if let Some(mut writer) = state.writer.take() {
            for bytes in state.frames.drain(..) {
                writer.write_all(&bytes).unwrap();
            }
        }
    }
}
