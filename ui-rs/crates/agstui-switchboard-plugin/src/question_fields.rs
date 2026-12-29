use crate::dialog_layout::Grid;
use agentstudio_gateway_contract::local_approval_wire::{
    GatewayApprovalAnswer, GatewayFieldAnswer, GatewayFieldValue as Value, GatewayQuestionAnswer,
    GatewayQuestionField as Field,
};
use opencode_plugin_abi::v2::Node;

#[derive(Default)]
pub struct QuestionForm {
    drafts: Vec<String>,
    choices: std::collections::BTreeMap<usize, Vec<u8>>,
    other: std::collections::BTreeSet<usize>,
    cursor: usize,
    reviewing: bool,
    index: usize,

    invalid: bool,
    too_long: bool,
}

fn details(field: &Field) -> (u8, &str, Option<&str>, bool) {
    match field {
        Field::Text {
            field_id,
            label,
            description,
            required,
        }
        | Field::Number {
            field_id,
            label,
            description,
            required,
        }
        | Field::Boolean {
            field_id,
            label,
            description,
            required,
        }
        | Field::SingleChoice {
            field_id,
            label,
            description,
            required,
            ..
        }
        | Field::MultiChoice {
            field_id,
            label,
            description,
            required,
            ..
        } => (*field_id, label, description.as_deref(), *required),
    }
}

fn parse(field: &Field, text: &str) -> Option<Value> {
    Some(match field {
        Field::Text { .. } => Value::Text { value: text.into() },
        Field::Number { .. } => {
            text.parse::<f64>().ok().filter(|n| n.is_finite())?;
            Value::Number { value: text.into() }
        }
        Field::Boolean { .. } => Value::Boolean {
            value: text.parse().ok()?,
        },
        Field::SingleChoice { .. } | Field::MultiChoice { .. } => return None,
    })
}

fn has_other(fields: &[Field], index: usize) -> bool {
    matches!(
        fields.get(index),
        Some(Field::SingleChoice { .. } | Field::MultiChoice { .. })
    ) && matches!(fields.get(index+1),Some(Field::Text{label,required:false,..}) if label=="Other")
}

fn companion(fields: &[Field], index: usize) -> bool {
    index.checked_sub(1).is_some_and(|i| has_other(fields, i))
}

fn question_label(fields: &[Field], index: usize, label: &str) -> String {
    if companion(fields, index)
        && let Some(previous) = index.checked_sub(1).and_then(|i| fields.get(i))
    {
        return format!("{} · Other", details(previous).1);
    }
    label.to_owned()
}

impl QuestionForm {
    pub fn single(fields: &[Field]) -> bool {
        fields.len() == 1 || (fields.len() == 2 && has_other(fields, 0))
    }
    fn skipped(&self, fields: &[Field], i: usize) -> bool {
        companion(fields, i) && !self.other.contains(&(i - 1))
    }
    fn selected(&self, index: usize) -> &[u8] {
        self.choices.get(&index).map_or(&[], Vec::as_slice)
    }

    pub fn choosing(&self, fields: &[Field]) -> bool {
        !self.reviewing
            && matches!(
                fields.get(self.index),
                Some(Field::SingleChoice { .. } | Field::MultiChoice { .. })
            )
    }

    pub fn choose(
        &mut self,
        fields: &[Field],
        event: &opencode_plugin_abi::interact::Event,
    ) -> bool {
        use crate::dialog_layout::{key_name, tapped};
        let Some(field) = fields.get(self.index) else {
            return false;
        };
        let (Field::SingleChoice { options, .. } | Field::MultiChoice { options, .. }) = field
        else {
            return false;
        };
        let multi = matches!(field, Field::MultiChoice { .. });
        let count = options.len() + usize::from(has_other(fields, self.index));
        let tap = tapped(event).and_then(|id| id.strip_prefix("choice-")?.parse::<usize>().ok());
        let mark = match (tap, key_name(event)) {
            (Some(i), _) if i < count => {
                self.cursor = i;
                true
            }
            (_, Some("up")) => {
                self.cursor = self.cursor.saturating_sub(1);
                !multi
            }
            (_, Some("down")) => {
                self.cursor = (self.cursor + 1).min(count.saturating_sub(1));
                !multi
            }
            (_, Some("right")) => true,
            (
                _,
                Some(
                    "enter" | "tab" | "shift+tab" | "left" | "pageup" | "pagedown" | "home" | "end",
                ),
            ) => return false,
            _ => return true,
        };
        self.invalid = false;
        if mark && self.cursor == options.len() && has_other(fields, self.index) {
            if multi && self.other.remove(&self.index) {
                return true;
            }
            self.other.insert(self.index);
            if !multi {
                self.choices.remove(&self.index);
            }
            self.invalid = false;
            return true;
        }
        if mark && let Some(option) = options.get(self.cursor) {
            let selected = self.choices.entry(self.index).or_default();
            let id = option.option_id;
            if multi && selected.contains(&id) {
                selected.retain(|&other| other != id);
            } else {
                if !multi {
                    selected.clear();
                    self.other.remove(&self.index);
                }
                selected.push(id);
            }
            self.invalid = false;
        }
        true
    }
    pub fn heading(&self, fields: &[Field]) -> String {
        if self.reviewing {
            return "Review answers".into();
        }
        let count = (0..fields.len()).filter(|&i| !companion(fields, i)).count();
        let current = (0..=self.index).filter(|&i| !companion(fields, i)).count();
        format!("Question {current} of {count}")
    }
    pub fn render(
        &self,
        fields: &[Field],
        grid: Grid<'_>,
        lines: &mut Vec<String>,
        footer: &mut Vec<Node>,
        editable: bool,
    ) {
        if self.reviewing {
            for (index, field) in fields.iter().enumerate() {
                if self.skipped(fields, index) {
                    continue;
                }
                let (_, label, _, _) = details(field);
                let label = question_label(fields, index, label);
                let text = self.text(index);
                let value = if let Field::SingleChoice { options, .. }
                | Field::MultiChoice { options, .. } = field
                {
                    self.selected(index)
                        .iter()
                        .filter_map(|id| {
                            options
                                .iter()
                                .find(|o| o.option_id == *id)
                                .map(|o| o.label.as_str())
                        })
                        .collect::<Vec<_>>()
                        .join(", ")
                } else {
                    text.to_owned()
                };
                let value = if value.is_empty() {
                    "(skipped)"
                } else {
                    &value
                };
                lines.extend(grid.agent_text(&format!("{label}: {value}")));
            }
            if editable {
                footer.push(grid.row("submit", "Enter send · ← back", true));
            }
            return;
        }
        let Some(field) = fields.get(self.index) else {
            return;
        };
        let (_, label, description, required) = details(field);
        let group = question_label(fields, self.index, label);
        lines.extend(grid.agent_text(&format!("{group}{}", if required { " *" } else { "" })));
        if let Some(description) = description {
            lines.extend(grid.agent_text(description));
        }
        if let Field::SingleChoice { options, .. } | Field::MultiChoice { options, .. } = field {
            let multi = matches!(field, Field::MultiChoice { .. });
            let room = grid.rows.saturating_sub(8).max(1);
            let first = (self.cursor + 1).saturating_sub(room);
            for (i, option) in options.iter().enumerate().skip(first).take(room) {
                let here = i == self.cursor;
                let mark = if self.selected(self.index).contains(&option.option_id) {
                    "[x]"
                } else {
                    "[ ]"
                };
                let arrow = if here { ">" } else { " " };
                let row = grid.row(
                    format!("label-{i}"),
                    &format!("{arrow} {mark} │ {}", option.label),
                    here,
                );
                if editable {
                    footer.push(crate::dialog_layout::tappable(&format!("choice-{i}"), row));
                } else {
                    footer.push(row);
                }
                if here {
                    lines.extend(grid.agent_text(&option.label));
                }
            }
            if has_other(fields, self.index) && options.len() < first + room {
                let here = self.cursor == options.len();
                let mark = if self.other.contains(&self.index) {
                    "[x]"
                } else {
                    "[ ]"
                };
                let arrow = if here { ">" } else { " " };
                let row = grid.row("other", &format!("{arrow} {mark} │ Other…"), here);
                footer.push(if editable {
                    crate::dialog_layout::tappable(&format!("choice-{}", options.len()), row)
                } else {
                    row
                });
            }
            if editable {
                let hint = if self.invalid {
                    if Self::single(fields) && self.selected(self.index).is_empty() {
                        "Choose an answer first."
                    } else {
                        "Check answer"
                    }
                } else if multi {
                    "Choose multiple · → toggle"
                } else {
                    "↑ ↓ choose"
                };
                footer.push(grid.row("choose", hint, true));
                footer.push(grid.row("confirm", "Enter confirm · ← back", true));
            }
            return;
        }
        if !editable {
            return;
        }
        let hint = match field {
            Field::Boolean { .. } => "Type true or false",
            Field::Number { .. } => "Type a number",
            Field::Text { .. } => "Type your answer",
            Field::SingleChoice { .. } | Field::MultiChoice { .. } => return,
        };
        let message = if self.too_long {
            agentstudio_gateway_contract::local_approval_wire::ANSWER_TOO_LONG.to_owned()
        } else if self.invalid
            && self.draft().trim().is_empty()
            && (Self::single(fields) || companion(fields, self.index))
        {
            "Write an answer first.".into()
        } else if self.invalid {
            format!("Check answer · {hint}")
        } else {
            hint.to_owned()
        };
        for (i, row) in grid.wrap(&message).into_iter().enumerate() {
            footer.push(grid.row(format!("field-{i}"), &row, true));
        }
        footer.push(Node::input(self.draft()).with_id("answer"));
        footer.push(grid.row(
            "submit",
            if Self::single(fields) {
                "Enter send"
            } else if self.index + 1 < fields.len() {
                "Tab next · Shift+Tab back"
            } else {
                "Enter review · ← back"
            },
            true,
        ));
    }
    fn text(&self, index: usize) -> &str {
        self.drafts.get(index).map_or("", String::as_str)
    }
    pub fn draft(&self) -> &str {
        self.text(self.index)
    }
    pub fn append(&mut self, text: &str) {
        self.edit("answer", &format!("{}{text}", self.draft()));
    }
    pub fn edit(&mut self, node: &str, text: &str) -> bool {
        if node != "answer" || self.reviewing {
            return false;
        }

        let value = agstui_projection::SanitizedText::sanitize(text)
            .as_str()
            .replace(['\n', '\t'], " ");
        if self.drafts.len() <= self.index {
            self.drafts.resize(self.index + 1, String::new());
        }
        if let Some(draft) = self.drafts.get_mut(self.index) {
            *draft = value;
        }
        self.invalid = false;
        self.too_long = false;
        true
    }
    pub fn reviewing(&self) -> bool {
        self.reviewing
    }
    pub fn back(&mut self, fields: &[Field]) {
        if !self.reviewing {
            self.index = self.index.saturating_sub(1);
        }
        if self.skipped(fields, self.index) {
            self.index = self.index.saturating_sub(1);
        }
        self.cursor = 0;
        self.reviewing = false;
        self.invalid = false;
        self.too_long = false;
    }
    fn validate(&mut self, fields: &[Field]) -> Option<GatewayQuestionAnswer> {
        let mut answers = Vec::new();
        for (index, field) in fields.iter().enumerate().take(self.index + 1) {
            if self.skipped(fields, index) {
                continue;
            }
            let (field_id, _, _, required) = details(field);
            let text = self.text(index);
            let parsed = match field {
                Field::SingleChoice { options, .. } | Field::MultiChoice { options, .. } => {
                    let ids = self.selected(index);
                    if ids.is_empty()
                        && (self.other.contains(&index) || (!required && !Self::single(fields)))
                    {
                        continue;
                    }
                    let valid = !ids.is_empty()
                        && match field {
                            Field::MultiChoice { min, max, .. } => {
                                (usize::from(*min)..=usize::from(*max)).contains(&ids.len())
                            }
                            _ => ids.len() == 1,
                        };
                    (valid
                        && ids
                            .iter()
                            .all(|id| options.iter().any(|o| o.option_id == *id)))
                    .then(|| Value::SelectedOptions {
                        selected_option_ids: ids.to_vec(),
                    })
                }
                _ if text.is_empty()
                    && !required
                    && !Self::single(fields)
                    && !companion(fields, index) =>
                {
                    continue;
                }
                _ => (!text.trim().is_empty())
                    .then(|| parse(field, text))
                    .flatten(),
            };
            let Some(value) = parsed else {
                self.index = index;
                self.invalid = true;
                return None;
            };
            answers.push(GatewayFieldAnswer { field_id, value });
        }
        let answer = GatewayQuestionAnswer::Answered { fields: answers };
        self.too_long = !answer.fits_limit();
        (!self.too_long).then_some(answer)
    }
    pub fn would_submit(&self, fields: &[Field]) -> bool {
        self.reviewing
            || (Self::single(fields)
                && (self.index + 1..fields.len()).all(|i| self.skipped(fields, i)))
    }
    pub fn answer(&mut self, fields: &[Field]) -> Option<GatewayApprovalAnswer> {
        if fields.is_empty() {
            return None;
        }
        let answer = self.validate(fields)?;
        let next = (self.index + 1..fields.len()).find(|&i| !self.skipped(fields, i));
        if self.would_submit(fields) {
            return Some(GatewayApprovalAnswer::Question { answer });
        }
        if let Some(next) = next {
            self.cursor = 0;
            self.index = next;
        } else {
            self.reviewing = true;
        }
        None
    }
}
