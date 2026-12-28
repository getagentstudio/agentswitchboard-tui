use opencode_plugin_abi::{
    Action, Attention, ComposerEdit, Dialog, Fetch, Host, Read, Registered, Render, RequestId,
    Rgba, Route, SlotInput, ThemeMode, Toast,
    interact::{Event, Handled},
    types::V2Event,
    v2::{Memo, MountId, Node, SurfaceInput, View},
};
use serde_json::{Value, json};
use std::{cell::RefCell, collections::HashMap};

pub const GRIDS: [(u16, u16); 6] = [(120, 36), (76, 30), (48, 24), (48, 12), (40, 24), (32, 24)];

#[derive(Default)]
pub struct Desktop {
    enabled: RefCell<HashMap<String, bool>>,
    pub route: Route,
    pub dispatched: RefCell<Vec<String>>,
    pub opened: RefCell<Option<String>>,
    pub composer: RefCell<Option<String>>,
    pub editor_hidden: std::cell::Cell<bool>,
    pub discard_edit: std::cell::Cell<bool>,
    pub notices: RefCell<Vec<String>>,
    pub fetches: RefCell<Option<Vec<Fetch>>>,
    pub edits: RefCell<Vec<String>>,
    pub toasts: RefCell<Option<Vec<Toast>>>,
    pub copied: RefCell<Option<String>>,
    pub focus: RefCell<Option<String>>,
    pub select: RefCell<Option<opencode_plugin_abi::Select>>,
}
impl Read for Desktop {
    fn route(&self) -> Route {
        self.route.clone()
    }
    fn composer(&self) -> Option<opencode_plugin_abi::Composer> {
        if self.editor_hidden.get() {
            return None;
        }
        Some(
            serde_json::from_value(json!({
                "text": self.composer.borrow().as_deref().unwrap_or_default(),
                "cursor": 0, "focused": self.opened.borrow().is_none()
            }))
            .unwrap(),
        )
    }
    fn theme_mode(&self) -> ThemeMode {
        ThemeMode::Dark
    }
    fn color(&self, _: &str) -> Option<Rgba> {
        None
    }
}
impl Host for Desktop {
    fn set_enabled(&self, name: &str, enabled: bool) {
        self.enabled.borrow_mut().insert(name.to_owned(), enabled);
    }
    fn storage_set(&self, _: &str, _: Value) {
        panic!("storage")
    }
    fn dispatch(&self, name: &str, input: Option<&str>) {
        assert!(matches!(self.route, Route::Session { .. }));
        assert!(input.is_none());
        self.dispatched.borrow_mut().push(name.to_owned());
    }
    fn toast(&self, toast: Toast) {
        self.toasts
            .borrow_mut()
            .as_mut()
            .expect("unexpected toast")
            .push(toast);
    }
    fn attention(&self, attention: Attention) {
        self.notices.borrow_mut().push(attention.message);
    }
    fn open_route(&self, _: &str) {
        panic!("open route")
    }
    fn edit_tab(&self, edit: opencode_plugin_abi::TabEdit) -> bool {
        assert!(
            matches!(edit,opencode_plugin_abi::TabEdit::Close{session:Some(id)} if matches!(&self.route,Route::Session{id:active} if *active==id))
        );
        true
    }
    fn navigate(&self, _: Route) {
        panic!("navigate")
    }
    fn try_fetch(&self, fetch: Fetch) -> Result<RequestId, String> {
        let mut slot = self.fetches.borrow_mut();
        let calls = slot
            .as_mut()
            .ok_or_else(|| "unexpected fetch".to_string())?;
        calls.push(fetch);
        u64::try_from(calls.len())
            .map(RequestId)
            .map_err(|_| "request count overflow".into())
    }
    fn copy(&self, text: &str, then: Option<Action>) {
        self.copied.replace(Some(text.into()));
        if let Some(Action::Command { name, input }) = then {
            self.dispatch(&name, input.as_deref());
        }
    }
    fn open_panel(&self, open: opencode_plugin_abi::interact::OpenPanel) {
        self.opened.replace(Some(open.surface));
    }
    fn close_panel(&self, surface: &str) {
        assert_eq!(self.opened.take().as_deref(), Some(surface));
    }
    fn focus(&self, node: &str) {
        self.focus.replace(Some(node.into()));
    }
    fn dialog(&self, dialog: Dialog) {
        match dialog {
            Dialog::Dismissable { dialog, .. } => self.dialog(*dialog),
            Dialog::Select(select) => *self.select.borrow_mut() = Some(select),
            Dialog::Surface(surface) => *self.opened.borrow_mut() = Some(surface.surface),
            Dialog::Close { key } => assert_eq!(self.opened.take(), Some(key)),
            _ => panic!("unexpected dialog"),
        }
    }
    fn edit_composer(&self, edit: ComposerEdit) {
        if self.editor_hidden.get() || self.discard_edit.get() {
            return;
        }
        if let ComposerEdit::Insert { text } = &edit
            && self.fetches.borrow().is_some()
        {
            self.composer
                .borrow_mut()
                .get_or_insert_with(String::new)
                .push_str(text);
            self.edits.borrow_mut().push(text.clone());
            return;
        }
        let ComposerEdit::Set { text } = edit else {
            panic!("only restoration is allowed")
        };
        *self.composer.borrow_mut() = Some(text);
    }
}

fn key_event(key: &str) -> Event {
    serde_json::from_value(json!({"type":"key","key":key})).unwrap()
}

pub fn view_text(node: &Node) -> String {
    match node {
        Node::Text { spans, .. } => spans.iter().map(|s| s.text.as_str()).collect(),
        Node::Input { value, .. } => value.clone(),
        Node::Box { children, .. } => children.iter().map(view_text).collect(),
        _ => panic!("unexpected dialog node"),
    }
}

impl Desktop {
    pub fn can_disable(&self, name: &str) -> bool {
        self.enabled.borrow().contains_key(name)
    }
    pub fn command_enabled(&self, name: &str) -> bool {
        *self
            .enabled
            .borrow()
            .get(name)
            .expect("command not configured")
    }

    pub fn open(&self, registry: &Registered, key: &str, name: &str) {
        let (command, _) = registry
            .commands()
            .find(|(cmd, _)| {
                cmd.slash.as_deref() == Some(key) || cmd.aliases.iter().any(|alias| alias == key)
            })
            .unwrap();
        assert_eq!(command.name, name);
        assert_eq!(self.command(registry, name), Handled::Consume);
        assert_eq!(self.opened.borrow().as_deref(), Some(name));
    }
    pub fn command(&self, registry: &Registered, name: &str) -> Handled {
        let (_, run) = registry.commands().find(|(c, _)| c.name == name).unwrap();
        if self.enabled.borrow().get(name) == Some(&false) {
            return Handled::Pass;
        }
        run(self, None)
    }
    pub fn wake(&self, registry: &Registered) {
        for handler in registry.wakes() {
            handler(self);
        }
    }
    pub fn key(&self, registry: &Registered, name: &str, key: &str) {
        let surface = registry.surfaces().iter().find(|s| s.name == name).unwrap();
        if key == "escape" {
            assert!(
                !surface
                    .layers
                    .iter()
                    .any(|layer| layer.keys.iter().any(|b| b.key == "escape"))
            );
            assert_eq!(self.opened.take().as_deref(), Some(name));
            let closed = serde_json::from_value(json!({"type":"closed","surface":name})).unwrap();
            surface.handler.as_ref().unwrap()(self, &closed);
            return;
        }
        assert!(
            surface
                .layers
                .iter()
                .any(|l| l.keys.iter().any(|b| b.key == key))
        );
        surface.handler.as_ref().unwrap()(self, &key_event(key));
    }
    pub fn input(&self, registry: &Registered, name: &str, text: &str) {
        let surface = registry.surfaces().iter().find(|s| s.name == name).unwrap();
        let event =
            serde_json::from_value(json!({"type":"submit","node":"query","text":text})).unwrap();
        surface.handler.as_ref().unwrap()(self, &event);
    }
    pub fn deliver(&self, registry: &Registered, event: &V2Event) {
        let (_, run) = registry
            .events()
            .find(|(kinds, _)| kinds.iter().any(|k| k == event.tag()))
            .unwrap();
        run(self, event);
    }
    pub fn render(&self, registry: &Registered, name: &str, (width, height): (u16, u16)) -> Node {
        if name != "switchboard.status" {
            assert_eq!(self.opened.borrow().as_deref(), Some(name));
        }
        let surface = registry.surfaces().iter().find(|s| s.name == name).unwrap();
        let mut input = SurfaceInput::default();
        (input.width, input.height) = (width, height);
        let node = (surface.view)(&mut View::new(
            self,
            &input,
            &MountId::new(name, name, 1),
            &mut Memo::default(),
            &mut |_| panic!("unexpected content"),
            &mut |_| {},
        ));
        assert!(node.children().len() <= usize::from(height - 3));
        let limit = if name == "switchboard.status" {
            width
        } else {
            width - 6
        };
        for row in node.children() {
            assert!(row.id().is_some() && view_text(row).chars().count() <= usize::from(limit));
        }
        node
    }
    pub fn status(&self, registry: &Registered, (width, height): (u16, u16)) -> String {
        use opencode_plugin_abi::Node as SlotNode;
        let (_, _, render) = registry.renders().next().unwrap();
        let mut input = SlotInput::default();
        (input.width, input.height) = (width, height);
        let Render::Show(SlotNode::Box { children, .. }) =
            render(self, &input, &Default::default())
        else {
            panic!("status hidden")
        };
        let status = self.render(registry, "switchboard.status", (width, height));
        assert_eq!(status.id(), Some("switchboard.status"));
        assert!(children.len() + status.children().len() <= usize::from(height));
        let actions = children
            .iter()
            .map(|row| {
                let SlotNode::Text { spans, .. } = row else {
                    panic!("not text")
                };
                let text = spans
                    .iter()
                    .map(|span| span.text.as_str())
                    .collect::<String>();
                assert!(text.chars().count() <= usize::from(width));
                text
            })
            .collect::<String>();
        view_text(&status) + &actions
    }
}
