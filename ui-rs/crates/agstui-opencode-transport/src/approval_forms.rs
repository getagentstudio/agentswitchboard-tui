use agentstudio_gateway_contract::local_approval_wire::{
    GatewayApprovalAnswer as Answer, GatewayApprovalOption, GatewayChoiceOption,
    GatewayFieldAnswer, GatewayFieldValue, GatewayOptionEffect as Effect,
    GatewayOptionLifetime as Lifetime, GatewayQuestionAnswer, GatewayQuestionField as Field,
    GatewayWaitingApproval as Offer,
};
use agstui_projection::SanitizedText;
use serde_json::{Value, json};

fn safe(text: &str) -> String {
    SanitizedText::escape_controls_single_line(text)
        .as_str()
        .to_owned()
}
fn options(choices: &[GatewayChoiceOption]) -> Vec<Value> {
    choices
        .iter()
        .map(|o| json!({"value":o.option_id.to_string(),"label":safe(&o.label)}))
        .collect()
}
fn field_info(field: &Field) -> (u8, &str, bool) {
    match field {
        Field::Text {
            field_id,
            label,
            required,
            ..
        }
        | Field::Number {
            field_id,
            label,
            required,
            ..
        }
        | Field::Boolean {
            field_id,
            label,
            required,
            ..
        }
        | Field::SingleChoice {
            field_id,
            label,
            required,
            ..
        }
        | Field::MultiChoice {
            field_id,
            label,
            required,
            ..
        } => (*field_id, label, *required),
    }
}
fn form_field(field: &Field) -> Value {
    let (id, title, required) = field_info(field);
    let mut value = match field {
        Field::Text { .. } => json!({"type":"string"}),
        Field::Number { .. } => json!({"type":"number"}),
        Field::Boolean { .. } => json!({"type":"boolean"}),
        Field::SingleChoice { options: items, .. } => {
            json!({"type":"string","options":options(items)})
        }
        Field::MultiChoice {
            options: items,
            min,
            max,
            ..
        } => json!({"type":"multiselect","options":options(items),"minItems":min,"maxItems":max}),
    };
    if let Some(obj) = value.as_object_mut() {
        obj.insert("title".into(), json!(safe(title)));
        obj.insert("key".into(), json!(id.to_string()));
        obj.insert("required".into(), json!(required));
    }
    value
}
pub(crate) fn describe(session: &str, item: &Offer) -> (bool, Value) {
    match item {
        Offer::ProviderApproval {
            request_id,
            title,
            subject,
            options,
            ..
        } => {
            let resources = subject.iter().map(|s| safe(s)).collect::<Vec<_>>();
            let mut row = json!({"id":request_id,"sessionID":session,"action":safe(title),"resources":resources});
            if options.iter().any(|o| {
                o.effect == Effect::Allow && o.allow_always && o.lasts == Lifetime::KeptUntilChanged
            }) && let Some(obj) = row.as_object_mut()
            {
                obj.insert("save".into(), json!(resources));
            }
            (false, row)
        }
        Offer::ProviderQuestion {
            request_id,
            prompt,
            fields,
        } => (
            true,
            json!({"id":request_id,"sessionID":session,"title":safe(prompt),"fields":fields.iter().map(form_field).collect::<Vec<_>>()}),
        ),
    }
}

fn choice(value: &Value, options: &[GatewayChoiceOption]) -> Option<u8> {
    let id = value.as_str()?.parse().ok()?;
    options.iter().any(|o| o.option_id == id).then_some(id)
}
fn field_value(field: &Field, value: &Value) -> Option<GatewayFieldValue> {
    Some(match field {
        Field::Text { .. } => GatewayFieldValue::Text {
            value: value.as_str()?.into(),
        },
        Field::Number { .. } => GatewayFieldValue::Number {
            value: value.as_number()?.to_string(),
        },
        Field::Boolean { .. } => GatewayFieldValue::Boolean {
            value: value.as_bool()?,
        },
        Field::SingleChoice { options, .. } => GatewayFieldValue::SelectedOptions {
            selected_option_ids: vec![choice(value, options)?],
        },
        Field::MultiChoice {
            options, min, max, ..
        } => {
            let ids = value
                .as_array()?
                .iter()
                .map(|v| choice(v, options))
                .collect::<Option<Vec<_>>>()?;
            if !(usize::from(*min)..=usize::from(*max)).contains(&ids.len())
                || ids.iter().collect::<std::collections::HashSet<_>>().len() != ids.len()
            {
                return None;
            }
            GatewayFieldValue::SelectedOptions {
                selected_option_ids: ids,
            }
        }
    })
}
pub(crate) fn answer(item: &Offer, form: bool, input: &Value) -> Option<Answer> {
    match (item, form) {
        (Offer::ProviderApproval { options, .. }, false) => {
            let decision = input.get("decision")?.as_str()?;
            let short = |o: &GatewayApprovalOption| {
                matches!(
                    o.lasts,
                    Lifetime::ThisRequest | Lifetime::ThisTurn | Lifetime::ThisSession
                )
            };
            let refusal = if options
                .iter()
                .any(|o| o.effect == Effect::Decline && short(o))
            {
                Effect::Decline
            } else {
                Effect::Abort
            };
            let mut matches = options.iter().filter(|o| match decision {
                "once" => {
                    o.effect == Effect::Allow && o.lasts == Lifetime::ThisRequest && !o.allow_always
                }
                "always" => {
                    o.effect == Effect::Allow
                        && o.allow_always
                        && o.lasts == Lifetime::KeptUntilChanged
                }
                "reject" => o.effect == refusal && short(o),
                _ => false,
            });
            let option_id = matches.next()?.id;
            ((1..=16).contains(&option_id)
                && options.iter().filter(|o| o.id == option_id).count() == 1
                && matches.next().is_none())
            .then_some(Answer::Approval { option_id })
        }
        (Offer::ProviderQuestion { fields, .. }, true) => {
            let values = input.get("answer")?.as_object()?;
            let mut answers = Vec::new();
            for field in fields {
                let (field_id, _, required) = field_info(field);
                if let Some(v) = values.get(&field_id.to_string()) {
                    answers.push(GatewayFieldAnswer {
                        field_id,
                        value: field_value(field, v)?,
                    });
                } else if required {
                    return None;
                }
            }
            if answers.len() != values.len() {
                return None;
            }
            Some(Answer::Question {
                answer: GatewayQuestionAnswer::Answered { fields: answers },
            })
        }
        _ => None,
    }
}

#[cfg(test)]
#[path = "approval_forms_test.rs"]
mod tests;
