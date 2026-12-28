use crate::dialog_layout::Grid;
use agentstudio_gateway_contract::local_approval_wire::{
    GatewayApprovalAnswer, GatewayFieldAnswer, GatewayFieldValue as Value, GatewayQuestionAnswer,
    GatewayQuestionField as Field,
};
use opencode_plugin_abi::v2::Node;

#[derive(Default)]
pub struct QuestionForm {
    answered: Vec<GatewayFieldAnswer>,
    index: usize,
    pub(crate) editing: bool,
    draft: String,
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

impl QuestionForm {
    pub fn render(
        &self,
        fields: &[Field],
        grid: Grid<'_>,
        lines: &mut Vec<String>,
        footer: &mut Vec<Node>,
        editable: bool,
    ) {
        for field in fields {
            let (id, label, description, required) = details(field);
            lines.extend(grid.agent_text(&format!(
                "{id}. {label}{}",
                if required { " *" } else { "" }
            )));
            if let Some(description) = description {
                lines.extend(grid.agent_text(description));
            }
            if let Field::SingleChoice { options, .. } | Field::MultiChoice { options, .. } = field
            {
                for option in options {
                    lines.extend(
                        grid.agent_text(&format!("{}: {}", option.option_id, option.label)),
                    );
                }
            }
        }
        if !editable {
            return;
        }
        if let Some(field) = fields.get(self.index) {
            let (id, _, _, _) = details(field);
            let hint = match field {
                Field::Boolean { .. } => "true/false",
                Field::Number { .. } => "number",
                Field::Text { .. } => "text",
                Field::SingleChoice { .. } => "choice ID",
                Field::MultiChoice { .. } => "IDs 1,2",
            };
            if self.too_long {
                for (index, row) in grid
                    .wrap(agentstudio_gateway_contract::local_approval_wire::ANSWER_TOO_LONG)
                    .iter()
                    .enumerate()
                {
                    footer.push(grid.row(format!("length-{index}"), row, true));
                }
            }
            let label = if self.invalid {
                format!("Invalid #{id}: {hint}")
            } else if self.editing {
                format!("Editing #{id}: {hint}")
            } else {
                format!("Tab edit #{id}: {hint}")
            };
            footer.push(grid.row("field", &label, true));
            footer.push(Node::input(&self.draft).with_id("answer"));
        }
        footer.push(grid.row(
            "submit",
            if self.index + 1 < fields.len() {
                "Enter next"
            } else {
                "Enter send"
            },
            true,
        ));
    }
    pub fn draft(&self) -> &str {
        &self.draft
    }
    pub fn append(&mut self, text: &str) {
        self.edit("answer", &format!("{}{text}", self.draft));
    }
    pub fn edit(&mut self, node: &str, text: &str) -> bool {
        if node != "answer" {
            return false;
        }
        self.editing = true;
        self.draft = agstui_projection::SanitizedText::sanitize(text)
            .as_str()
            .replace(['\n', '\t'], " ");
        self.invalid = false;
        self.too_long = false;
        true
    }
    pub fn answer(&mut self, fields: &[Field]) -> Option<GatewayApprovalAnswer> {
        if let Some(field) = fields.get(self.index) {
            let (field_id, _, _, required) = details(field);
            if required || !self.draft.is_empty() {
                self.invalid = true;
                if self.draft.is_empty() {
                    return None;
                }
                let value = parse(field, &self.draft)?;
                self.invalid = false;
                self.answered.push(GatewayFieldAnswer { field_id, value });
                let candidate = GatewayQuestionAnswer::Answered {
                    fields: std::mem::take(&mut self.answered),
                };
                self.too_long = !candidate.fits_limit();
                if let GatewayQuestionAnswer::Answered { fields } = candidate {
                    self.answered = fields;
                }
                if self.too_long {
                    self.answered.pop();
                    return None;
                }
            }
            self.draft.clear();
            self.index += 1;
            if self.index < fields.len() {
                self.editing = true;
                return None;
            }
        }
        self.editing = false;
        self.index = 0;
        Some(GatewayApprovalAnswer::Question {
            answer: GatewayQuestionAnswer::Answered {
                fields: std::mem::take(&mut self.answered),
            },
        })
    }
}
