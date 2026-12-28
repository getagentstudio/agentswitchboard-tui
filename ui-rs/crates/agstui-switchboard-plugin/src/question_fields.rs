use crate::dialog_layout::Grid;
use agentstudio_gateway_contract::local_approval_wire::{
    GatewayApprovalAnswer, GatewayFieldAnswer, GatewayFieldValue as Value, GatewayQuestionAnswer,
    GatewayQuestionField as Field,
};
use opencode_plugin_abi::v2::Node;

#[derive(Default)]
pub struct QuestionForm {
    drafts: Vec<String>,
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
        Field::SingleChoice { options, .. } | Field::MultiChoice { options, .. } => {
            let mut selected_option_ids = Vec::new();
            for part in text.split(',') {
                let id = part.trim().parse().ok()?;
                if !options.iter().any(|o| o.option_id == id) || selected_option_ids.contains(&id) {
                    return None;
                }
                selected_option_ids.push(id);
            }
            let count = u8::try_from(selected_option_ids.len()).ok()?;
            match field {
                Field::MultiChoice { min, max, .. } if (*min..=*max).contains(&count) => {}
                Field::SingleChoice { .. } if count == 1 => {}
                _ => return None,
            }
            Value::SelectedOptions {
                selected_option_ids,
            }
        }
    })
}

fn question_label(fields: &[Field], index: usize, label: &str) -> String {
    if label == "Other"
        && let Some(previous) = index.checked_sub(1).and_then(|i| fields.get(i))
    {
        return format!("{} · Other", details(previous).1);
    }
    label.to_owned()
}

impl QuestionForm {
    pub fn heading(&self, fields: &[Field]) -> String {
        if self.reviewing {
            return "Review answers".into();
        }
        let numbered = |field: &&Field| !matches!(field,Field::Text{label,..} if label=="Other");
        let count = fields.iter().filter(numbered).count().max(1);
        let current = fields
            .iter()
            .take(self.index + 1)
            .filter(numbered)
            .count()
            .max(1);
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
                let (_, label, _, _) = details(field);
                let label = question_label(fields, index, label);
                let text = self.text(index);
                let value = if text.is_empty() {
                    "(skipped)".to_string()
                } else if let Field::SingleChoice { options, .. }
                | Field::MultiChoice { options, .. } = field
                {
                    text.split(',')
                        .filter_map(|part| {
                            let id = part.trim().parse::<u8>().ok()?;
                            Some(
                                options
                                    .iter()
                                    .find(|option| option.option_id == id)?
                                    .label
                                    .as_str(),
                            )
                        })
                        .collect::<Vec<_>>()
                        .join(", ")
                } else {
                    text.into()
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
            for option in options {
                lines.extend(grid.agent_text(&format!("{}: {}", option.option_id, option.label)));
            }
        }
        if !editable {
            return;
        }
        let hint = match field {
            Field::Boolean { .. } => "Type true or false",
            Field::Number { .. } => "Type a number",
            Field::Text { .. } => "Type your answer",
            Field::SingleChoice { .. } => "Type one number",
            Field::MultiChoice { .. } => "Type numbers, e.g. 1,2",
        };
        let message = if self.too_long {
            agentstudio_gateway_contract::local_approval_wire::ANSWER_TOO_LONG.to_owned()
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
            if fields.len() == 1 {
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
    pub fn back(&mut self) {
        if !self.reviewing {
            self.index = self.index.saturating_sub(1);
        }
        self.reviewing = false;
        self.invalid = false;
        self.too_long = false;
    }
    fn validate(&mut self, fields: &[Field]) -> Option<GatewayQuestionAnswer> {
        let mut answers = Vec::new();
        for (index, field) in fields.iter().enumerate().take(self.index + 1) {
            let (field_id, _, _, required) = details(field);
            let text = self.text(index);
            if text.is_empty() && !required {
                continue;
            }
            let Some(value) = (!text.is_empty()).then(|| parse(field, text)).flatten() else {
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
    pub fn answer(&mut self, fields: &[Field]) -> Option<GatewayApprovalAnswer> {
        if fields.is_empty() {
            return None;
        }
        let answer = self.validate(fields)?;
        if self.reviewing || fields.len() == 1 {
            return Some(GatewayApprovalAnswer::Question { answer });
        }
        if self.index + 1 < fields.len() {
            self.index += 1;
        } else {
            self.reviewing = true;
        }
        None
    }
}
