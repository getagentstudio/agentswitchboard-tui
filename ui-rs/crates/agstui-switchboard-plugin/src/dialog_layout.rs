use agstui_projection::SanitizedText;
use opencode_plugin_abi::{
    Command, Dialog, DialogSurface, Host, PanelSize, Read, Setup, Span,
    interact::{Bind, Event, Handled, Layer, LayerScope},
    v2::{Node, View},
};

// OpenCode owns Escape for Place::Dialog and delivers Event::Closed.
pub const NAVIGATION: &[&str] = &["up", "down", "pageup", "pagedown", "home", "end"];

const AGENT_BAR: &str = "│ ";

pub fn layer(scope: LayerScope, keys: &[&str]) -> Layer {
    let mut layer = Layer::default();
    layer.scope = scope;
    layer.priority = 1;
    layer.keys = keys.iter().map(|&key| Bind::new(key, key)).collect();
    layer
}

pub fn register_dialog(setup: &mut Setup<'_>, name: &'static str, title: &str) {
    let mut command = Command::new(name).title(title).palette();
    if name == crate::search_dialog_surface::NAME {
        command = command.slash("search").aliases(vec!["find".to_owned()]);
    } else {
        command = command
            .slash("sessions")
            .aliases(["session", "resume", "continue"].map(String::from).to_vec());
    }
    setup.command(command, move |host, _| open(host, name));
}

pub fn open(host: &dyn Host, name: &str) {
    host.dialog(Dialog::Surface(
        DialogSurface::new(name).size(PanelSize::XLarge).centered(),
    ));
    if name == crate::search_dialog_surface::NAME {
        host.focus("query");
    }
}

pub fn close(host: &dyn Host, name: &str) {
    host.dialog(Dialog::Close { key: name.into() });
}

pub fn close_on_input(host: &dyn Host, name: &str, event: &Event) -> Handled {
    close(host, name);
    // OpenCode restores focus when it flushes Close. Consuming a press then
    // captures it and refocuses the departing surface (interact::pointed).
    // Leave the press to the dialog panel, but keep Enter out of the composer.
    if tapped(event).is_some() {
        Handled::Pass
    } else {
        Handled::Consume
    }
}

pub fn tappable(id: &str, line: Node) -> Node {
    let mut row = Node::column(vec![line]).with_id(id);
    if let Node::Box { interact, .. } = &mut row {
        interact.pointer = true;
    }
    row
}

pub fn tapped(event: &Event) -> Option<&str> {
    use opencode_plugin_abi::interact::{Button, PointerKind};
    match event {
        Event::Pointer(p) if p.kind == PointerKind::Down && p.button == Some(Button::Left) => {
            Some(&p.node)
        }
        _ => None,
    }
}

pub fn key_name(event: &Event) -> Option<&str> {
    if let Event::Key(key) = event {
        Some(&key.key)
    } else {
        None
    }
}

#[derive(Clone, Copy)]
pub struct Grid<'a> {
    pub width: usize,
    pub rows: usize,
    pub read: &'a dyn Read,
}

impl<'a> Grid<'a> {
    pub fn dialog(view: &View<'a>) -> Self {
        let (cols, rows) = view.read.info().size;
        // A centered, untitled host dialog reserves three rows. Its body
        // height is content-driven and must not feed back into pagination.
        let cols = if cols == 0 { view.input.width } else { cols };
        let rows = if rows == 0 { view.input.height } else { rows };
        let available = cols.saturating_sub(6);
        let width = if view.input.width == 0 {
            available
        } else {
            available.min(view.input.width)
        };
        Self {
            width: usize::from(width.max(12)),
            rows: usize::from(rows.saturating_sub(3).max(1)),
            read: view.read,
        }
    }

    pub fn wrap(self, text: &str) -> Vec<String> {
        self.wrap_sanitized(SanitizedText::sanitize(text))
    }

    pub fn wrap_literal(self, text: &str) -> Vec<String> {
        self.wrap_sanitized(SanitizedText::escape_controls(text))
    }

    /// Text an agent wrote, whole, each row behind a bar. Rows without the bar are Switchboard's own.
    pub fn agent_text(self, text: &str) -> Vec<String> {
        let width = self.width.saturating_sub(AGENT_BAR.chars().count());
        let mut rows = Self { width, ..self }.wrap_literal(text);
        for row in &mut rows {
            row.insert_str(0, AGENT_BAR);
        }
        rows
    }

    /// The line between what an agent wrote and Switchboard's controls. It says how much is still below.
    pub fn divider(self, rows_below: usize) -> String {
        let mut line = if rows_below == 0 {
            String::new()
        } else {
            format!("── ↓ {rows_below} more below ")
        };
        let drawn = line.chars().count();
        line.extend(std::iter::repeat_n('─', self.width.saturating_sub(drawn)));
        line
    }

    fn wrap_sanitized(self, safe: SanitizedText) -> Vec<String> {
        let mut lines = Vec::new();
        for paragraph in safe.as_str().split('\n') {
            let mut line = String::new();
            let mut cells = 0;
            for token in paragraph.split_inclusive(|ch: char| ch.is_ascii_whitespace()) {
                let word = token.trim_end_matches(|ch: char| ch.is_ascii_whitespace());
                let word_cells = word.chars().map(|ch| self.char_cells(ch)).sum::<usize>();
                if word_cells <= self.width && cells + word_cells > self.width {
                    lines.push(std::mem::take(&mut line));
                    cells = 0;
                }
                for ch in token.chars() {
                    let ch = if ch == '\t' { ' ' } else { ch };
                    let width = self.char_cells(ch);
                    if cells + width > self.width {
                        lines.push(std::mem::take(&mut line));
                        cells = 0;
                    }
                    line.push(ch);
                    cells += width;
                }
            }
            lines.push(line);
        }
        lines
    }

    fn char_cells(self, ch: char) -> usize {
        if ch.is_ascii() {
            return 1;
        }
        let mut bytes = [0; 4];
        usize::try_from(self.read.measure(ch.encode_utf8(&mut bytes)).cells)
            .unwrap_or(2)
            .clamp(1, 2)
    }

    pub fn row(self, id: impl Into<String>, text: &str, emphasis: bool) -> Node {
        self.row_with_suffix(id, text, "", emphasis)
    }

    pub fn row_with_suffix(
        self,
        id: impl Into<String>,
        text: &str,
        suffix: &str,
        emphasis: bool,
    ) -> Node {
        let reserved = suffix.chars().map(|ch| self.char_cells(ch)).sum::<usize>();
        let width = self.width.saturating_sub(reserved);
        let mut lines = Self { width, ..self }.wrap(text).into_iter();
        let mut first = lines.next().unwrap_or_default();
        if lines.next().is_some() && width > 0 {
            first.truncate(
                first
                    .trim_end_matches(|ch: char| ch.is_ascii_whitespace())
                    .len(),
            );
            while !first.is_empty()
                && first.chars().map(|ch| self.char_cells(ch)).sum::<usize>() >= width
            {
                first.pop();
            }
            first.push('…');
        }
        first.push_str(suffix);
        let span = Span::new(first);
        Node::text([if emphasis { span.bold() } else { span }]).with_id(id)
    }
}

#[derive(Default)]
pub struct Cursor {
    pub position: usize,
    pub page: usize,
    pub last: usize,
}

impl Cursor {
    pub fn fit(&mut self, page: usize, last: usize) {
        self.page = page.max(1);
        self.last = last;
        self.position = self.position.min(last);
    }

    pub fn window(&mut self, rows: usize, count: usize) -> std::ops::Range<usize> {
        self.fit(rows, count.saturating_sub(1));
        let start = self.position.saturating_add(1).saturating_sub(self.page);
        start..count.min(start.saturating_add(self.page))
    }

    pub fn navigate(&mut self, key: &str) -> bool {
        self.position = match key {
            "up" => self.position.saturating_sub(1),
            "down" => self.position.saturating_add(1),
            "pageup" => self.position.saturating_sub(self.page),
            "pagedown" => self.position.saturating_add(self.page),
            "home" => 0,
            "end" => self.last,
            _ => return false,
        }
        .min(self.last);
        true
    }
}

#[cfg(test)]
#[path = "dialog_layout_test.rs"]
mod tests;
