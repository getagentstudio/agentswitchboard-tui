use crate::{
    ActiveSession, PluginAction, PluginHandle, ScreenSnapshot, SwitchboardPluginState, plugin,
    with_bound_state,
};
use agentstudio_gateway_contract::session_contract::SessionRef;
use opencode_plugin_abi::{
    Registered,
    interact::{Event, Handled},
    v2::{Memo, MountId, Node, SurfaceInput, View},
};
use serde_json::json;
use std::sync::{
    Arc, Mutex,
    mpsc::{self, Receiver},
};

pub const GRIDS: [(u16, u16); 6] = [(120, 36), (76, 30), (48, 24), (48, 12), (40, 24), (32, 24)];

pub fn active() -> ActiveSession {
    let target: SessionRef = serde_json::from_value(json!({
        "sessionId":"ses_test",
        "endpoint":{"serviceId":"00000000-0000-0000-0000-000000000001","endpointId":"codex-local"}
    }))
    .unwrap();
    ActiveSession {
        target,
        approvals: None,
        connection: Default::default(),
        live_revision: 0,
        transcript_ready: true,
        pending: vec![],
        commands: vec![],
        catalog_notice: None,

        closed: false,
        archived: false,
        approvals_slow: false,

        unreadable_waiting: None,
        waiting_prompts: vec![],
        queue_paused: None,
        turn_unresolved: false,
        running_turn_id: None,
        newer_trimmed: false,
        newest_too_large: false,
    }
}

pub struct Fixture {
    pub now: Arc<std::sync::atomic::AtomicU64>,
    pub screen: Arc<Mutex<ScreenSnapshot>>,
    pub registry: Registered,
    pub handle: PluginHandle,
    pub actions: Receiver<PluginAction>,
}

impl Fixture {
    pub fn new(screen: ScreenSnapshot) -> Self {
        let screen = Arc::new(Mutex::new(screen));
        let read = screen.clone();
        let (send, actions) = mpsc::channel();
        let now = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let reader = now.clone();
        let handle = PluginHandle::new(
            SwitchboardPluginState::new(
                move || read.lock().unwrap().clone(),
                move |a| send.send(a).unwrap(),
            )
            .with_clock(move || reader.load(std::sync::atomic::Ordering::SeqCst)),
        );
        let plugin = plugin();
        let mut registry = Registered::new(plugin.id, None);
        with_bound_state(handle.clone(), || (plugin.setup)(&mut registry.setup())).unwrap();
        Self {
            now,
            screen,
            registry,
            handle,
            actions,
        }
    }
    pub fn view(&self, name: &str, grid: (u16, u16)) -> Node {
        let frame = self.view_now(name, grid);
        // Ordinary interaction cases act after reading. Timing cases use view_now.
        self.now.fetch_add(700, std::sync::atomic::Ordering::SeqCst);
        frame
    }
    pub fn view_now(&self, name: &str, (width, height): (u16, u16)) -> Node {
        if name == "switchboard.status" {
            let mut host = Registered::new("test", None);
            let mut input = opencode_plugin_abi::SlotInput::default();
            (input.width, input.height) = (width, height);
            let (_, _, paint) = self
                .registry
                .renders()
                .find(|(_, slot, _)| slot.path == "session.composer.top")
                .unwrap();
            return match paint(host.setup().host(), &input, &Default::default()) {
                opencode_plugin_abi::Render::Show(node) => Node::from(node),
                _ => Node::column(vec![]),
            };
        }
        let surface = self
            .registry
            .surfaces()
            .iter()
            .find(|s| s.name == name)
            .unwrap();
        let mut input = SurfaceInput::default();
        (input.width, input.height) = (width, height);
        let mut host = Registered::new("test", None);
        let setup = host.setup();
        let node = (surface.view)(&mut View::new(
            setup.host(),
            &input,
            &MountId::new(name, name, 1),
            &mut Memo::default(),
            &mut |_| panic!("unexpected content"),
            &mut |_| {},
        ));
        assert_eq!(node.id(), Some(name));
        assert!(node.children().len() <= usize::from(height - 3));
        for row in node.children() {
            assert!(row.id().is_some());
            assert!(
                text(row).chars().count() <= usize::from(width - 6),
                "{row:?}"
            );
        }
        node
    }
    pub fn event(&self, name: &str, event: serde_json::Value) -> Handled {
        let event: Event = serde_json::from_value(event).unwrap();
        let handler = self
            .registry
            .surfaces()
            .iter()
            .find(|s| s.name == name)
            .unwrap()
            .handler
            .as_ref()
            .unwrap();
        handler(Registered::new("host", None).setup().host(), &event)
    }
    pub fn key(&self, name: &str, key: &str) -> Handled {
        self.event(name, json!({"type":"key","key":key}))
    }
    pub fn tap(&self, name: &str, node: &str) {
        self.event(name,json!({"type":"pointer","kind":"down","button":"left","node":node,"x":0,"y":0,"screen_x":0,"screen_y":0}));
    }
    pub fn tap_and_confirm(&self, name: &str, choice: &str) {
        self.event(
            name,
            json!({"type":"pointer","kind":"down","button":"left",
            "node":format!("choice-{choice}"),"x":0,"y":0,"screen_x":0,"screen_y":0}),
        );
        assert!(
            self.actions.try_recv().is_err(),
            "tap submitted without Enter"
        );
        self.key(name, "enter");
    }
    pub fn command(&self, name: &str) -> Handled {
        let (_, run) = self
            .registry
            .commands()
            .find(|(c, _)| c.name == name)
            .unwrap();
        run(Registered::new("host", None).setup().host(), None)
    }
}

/// Whether every character is plain, but for the bars and marks the dialogs draw themselves.
pub fn plain(shown: &str) -> bool {
    shown
        .chars()
        .all(|ch| (ch.is_ascii() && !ch.is_control()) || "│─·↓←→…".contains(ch))
}

pub fn text(node: &Node) -> String {
    match node {
        Node::Text { spans, .. } => spans.iter().map(|s| s.text.as_str()).collect(),
        Node::Box { children, .. } => children.iter().map(text).collect(),
        Node::Input { value, .. } => value.clone(),
        _ => panic!("unexpected node {node:?}"),
    }
}
