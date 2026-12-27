//! The approval document. Only agent-supplied rows carry the vertical bar.
use crate::dialog_layout::Grid;
use agentstudio_gateway_contract::local_approval_wire::{
    GatewayAttachmentKind, GatewayToolInput, GatewayToolKind, GatewayWaitingApproval as Offer,
};
use agstui_projection::{SanitizedText, approval_input_members};

pub(super) fn category(kind: GatewayToolKind) -> &'static str {
    match kind {
        GatewayToolKind::Execute => " · run a command",
        GatewayToolKind::Read => " · read",
        GatewayToolKind::Edit => " · edit",
        GatewayToolKind::Delete => " · delete",
        GatewayToolKind::Move => " · move",
        GatewayToolKind::Search => " · search",
        GatewayToolKind::Think => " · think",
        GatewayToolKind::Fetch => " · fetch",
        GatewayToolKind::SwitchMode => " · change mode",
        GatewayToolKind::Other => "",
    }
}

struct Document<'a> {
    grid: Grid<'a>,
    lines: Vec<String>,
}

impl Document<'_> {
    fn label(&mut self, text: &str) {
        self.lines.extend(self.grid.wrap(text));
    }

    fn agent(&mut self, text: &str) {
        self.marked("", text);
    }

    fn marked(&mut self, prefix: &str, text: &str) {
        if text.is_empty() || text.bytes().all(|b| b == b' ') {
            let empty = if text.is_empty() {
                "(empty)"
            } else {
                "(only spaces)"
            };
            self.label(&format!("{prefix}{empty}"));
            return;
        }
        let grid = Grid {
            width: self.grid.width.saturating_sub(prefix.chars().count()),
            ..self.grid
        };
        let mut rows = if text.contains('\t') {
            grid.agent_text(&text.replace('\t', "\\t"))
        } else {
            grid.agent_text(text)
        };
        if !prefix.is_empty() {
            for row in &mut rows {
                row.insert_str("│ ".len(), prefix);
            }
        }
        self.lines.extend(rows);
    }

    fn member_name(&mut self, name: &str) {
        if name.is_empty() {
            self.label("(empty name):");
        } else if name.bytes().all(|b| b == b' ') {
            self.label("(only spaces):");
        } else {
            let safe = SanitizedText::escape_controls_single_line(name);
            // Leading spaces in a name must not put it in the value column.
            let name = match safe.as_str().strip_prefix("  ") {
                Some(tail) => format!(r"\x20 {tail}:"),
                None => format!("{}:", safe.as_str()),
            };
            self.single_line("", &name);
        }
    }

    fn named(&mut self, label: &str, text: &str) {
        let safe = SanitizedText::escape_controls_single_line(text);
        if text.bytes().all(|b| b == b' ') {
            if !label.is_empty() {
                self.label(label);
            }
            self.agent(text);
        } else if label.chars().count() + 5 >= self.grid.width {
            self.label(label);
            self.single_line("", safe.as_str());
        } else {
            self.single_line(label, safe.as_str());
        }
    }

    // Indent the bar of a continuation, so it cannot start another field or path.
    fn single_line(&mut self, label: &str, text: &str) {
        let prefix = if label.is_empty() {
            String::new()
        } else {
            format!("{label} ")
        };
        let grid = Grid {
            width: self
                .grid
                .width
                .saturating_sub(prefix.chars().count().max(2)),
            ..self.grid
        };
        let mut rows = grid.agent_text(text).into_iter();
        if let Some(first) = rows.next() {
            self.lines.push(format!("{prefix}{first}"));
        }
        self.lines.extend(rows.map(|row| format!("  {row}")));
    }

    fn input(&mut self, input: &GatewayToolInput) {
        let GatewayToolInput::Reported { json } = input else {
            self.label("The agent didn't say what the input is.");
            return;
        };
        let Some(members) = approval_input_members(json) else {
            self.label("Input, as sent:");
            self.agent(json);
            return;
        };
        if members.is_empty() {
            return;
        }
        self.label("Input:");
        for first in [true, false] {
            for (name, value) in &members {
                if matches!(name.as_str(), "command" | "CommandLine") != first {
                    continue;
                }
                self.member_name(name);
                self.marked("  ", value);
            }
        }
    }

    fn legacy(&mut self, title: &str, subject: Option<&str>, description: Option<&str>) {
        self.label("The agent asks:");
        self.lines.extend(
            self.grid
                .agent_text(SanitizedText::escape_controls_single_line(title).as_str()),
        );
        if let Some(text) = subject {
            self.label("Exact request:");
            self.lines.extend(self.grid.agent_text(text));
        }
        if let Some(text) = description {
            self.label("Its description:");
            self.lines.extend(self.grid.agent_text(text));
        }
        if [(Some(title), 200), (subject, 500), (description, 2000)]
            .into_iter()
            .any(|(text, limit)| {
                text.is_some_and(|s| s.ends_with('…') && s.chars().count() == limit)
            })
        {
            self.label("Shortened by an older version.");
        }
    }
}

fn size_label(bytes: u64) -> String {
    let (scale, unit) = match bytes {
        0..=999 => return format!("{bytes} B"),
        1000..=999_999 => (1000, "KB"),
        _ => (1_000_000, "MB"),
    };
    let tenths = (u128::from(bytes) * 10 + scale / 2) / scale;
    format!("{}.{:01} {unit}", tenths / 10, tenths % 10)
}

pub(super) fn document(grid: Grid<'_>, offer: &Offer) -> Vec<String> {
    let mut doc = Document {
        grid,
        lines: Vec::new(),
    };
    match offer {
        Offer::ProviderApproval {
            title,
            subject,
            description,
            ..
        } => doc.legacy(title, subject.as_deref(), description.as_deref()),
        Offer::ProviderQuestion { prompt, .. } => {
            doc.label("The agent asks:");
            doc.lines.extend(grid.agent_text(prompt));
        }
        Offer::NotShown { .. } => {
            doc.label("This Mac's Switchboard is too old to show this request.");
            doc.label("Update it, or answer on the web.");
        }
        Offer::ProviderToolRequest {
            title,
            tool,
            input,
            changes,
            texts,
            locations,
            attachments,
            ..
        } => {
            doc.label("The agent asks:");
            doc.agent(title);
            if let Some(name) = tool {
                doc.named("Tool:", name);
            }
            doc.input(input);
            for (index, change) in changes.iter().enumerate() {
                if let Some(old) = &change.old_text {
                    doc.named(
                        &format!("Change {} of {} ·", index + 1, changes.len()),
                        &change.path,
                    );
                    doc.marked("- ", old);
                } else {
                    doc.named("New file ·", &change.path);
                }
                doc.marked("+ ", &change.new_text);
            }
            for (index, text) in texts.iter().enumerate() {
                if texts.len() == 1 {
                    doc.label("The agent adds:");
                } else {
                    doc.label(&format!(
                        "The agent adds ({} of {}):",
                        index + 1,
                        texts.len()
                    ));
                }
                doc.agent(text);
            }
            if !locations.is_empty() {
                doc.label("Places:");
            }
            for place in locations {
                if let Some(line) = place.line {
                    doc.named(&format!("Line {line} ·"), &place.path);
                } else {
                    doc.named("", &place.path);
                }
            }
            if !attachments.is_empty() {
                doc.label("Not shown here:");
            }
            for attachment in attachments {
                let kind = match attachment.kind {
                    GatewayAttachmentKind::Image => "image",
                    GatewayAttachmentKind::Audio => "audio",
                    GatewayAttachmentKind::Resource => "resource",
                    GatewayAttachmentKind::Terminal => "terminal",
                };
                let label = match attachment.size {
                    Some(bytes) => format!("{kind} · {}", size_label(bytes)),
                    None => kind.to_owned(),
                };
                if let Some(name) = &attachment.name {
                    doc.named(&format!("{label} ·"), name);
                } else {
                    doc.label(&label);
                }
            }
        }
    }
    doc.lines
}
