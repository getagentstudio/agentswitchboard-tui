//! Between Central's approval shapes (`approval-request-protocol`) and the screen's
//! (`local_approval_wire`). The one rule this module owns is `approvals/R20` as the screen
//! applies it: an option may be offered as "Always" only when it allows and its adapter states
//! it is kept until changed, and where (`R51` case 3).

use agentstudio_gateway_contract::local_approval_wire::{
    ApprovalDecideReply as WireDecideReply, GatewayApprovalAnswer, GatewayApprovalOption,
    GatewayChoiceOption, GatewayFieldValue, GatewayOptionEffect, GatewayOptionLifetime,
    GatewayQuestionAnswer, GatewayQuestionField, GatewayWaitingApproval,
};
use approval_request_protocol::{
    Answer, ApprovalDecideReply, ApprovalOffer, ChoiceOption, DecidedBy, OfferedOption,
    OfferedOptionId, OptionEffect, OptionLifetime, QuestionAnswer, QuestionAnswerValue,
    QuestionField, QuestionFieldAnswer, QuestionFieldId, QuestionNumber, QuestionOffer,
    RequestView,
};

/// Whether `option` may be offered as "Always": an allow kept until changed in a stated place.
/// An option that lasts this request, this turn or this session, or whose lifetime the adapter
/// could not verify, never is.
#[must_use]
pub const fn allows_always(option: &OfferedOption) -> bool {
    matches!(option.effect, OptionEffect::Allow)
        && matches!(option.lasts, OptionLifetime::KeptUntilChanged { .. })
}

/// The screen's form of a request Central still holds as waiting; `None` once it has ended.
#[must_use]
pub fn waiting_approval(view: &RequestView) -> Option<GatewayWaitingApproval> {
    if !is_waiting(view) {
        return None;
    }
    let request_id = view.request_id().to_string();
    if let Some(offer) = view.provider_approval_offer() {
        return Some(approval(request_id, offer));
    }
    view.provider_question_offer()
        .map(|offer| question(request_id, offer))
}

/// The view's state is not exposed by the protocol crate; its wire form names it.
fn is_waiting(view: &RequestView) -> bool {
    serde_json::to_value(view).is_ok_and(|value| {
        value
            .get("state")
            .and_then(|state| state.get("kind"))
            .and_then(serde_json::Value::as_str)
            == Some("waiting")
    })
}

fn approval(request_id: String, offer: &ApprovalOffer) -> GatewayWaitingApproval {
    GatewayWaitingApproval::ProviderApproval {
        request_id,
        title: offer.title.as_str().to_owned(),
        description: offer
            .description
            .as_ref()
            .map(|text| text.as_str().to_owned()),
        subject: offer.subject.as_ref().map(|text| text.as_str().to_owned()),
        options: offer
            .options
            .as_slice()
            .iter()
            .map(|option| GatewayApprovalOption {
                id: option.id.get(),
                label: option.label.as_str().to_owned(),
                effect: match option.effect {
                    OptionEffect::Allow => GatewayOptionEffect::Allow,
                    OptionEffect::Decline => GatewayOptionEffect::Decline,
                    OptionEffect::Abort => GatewayOptionEffect::Abort,
                },
                lasts: match option.lasts {
                    OptionLifetime::ThisRequest {} => GatewayOptionLifetime::ThisRequest,
                    OptionLifetime::ThisTurn { .. } => GatewayOptionLifetime::ThisTurn,
                    OptionLifetime::ThisSession { .. } => GatewayOptionLifetime::ThisSession,
                    OptionLifetime::KeptUntilChanged { .. } => {
                        GatewayOptionLifetime::KeptUntilChanged
                    }
                    OptionLifetime::NotVerified {} => GatewayOptionLifetime::NotVerified,
                },
                allow_always: allows_always(option),
            })
            .collect(),
    }
}

fn question(request_id: String, offer: &QuestionOffer) -> GatewayWaitingApproval {
    GatewayWaitingApproval::ProviderQuestion {
        request_id,
        prompt: offer.prompt.as_str().to_owned(),
        fields: offer.fields.as_slice().iter().map(question_field).collect(),
    }
}

fn question_field(field: &QuestionField) -> GatewayQuestionField {
    let text = |label: &approval_request_protocol::Label| label.as_str().to_owned();
    let about = |description: &Option<approval_request_protocol::Description>| {
        description.as_ref().map(|text| text.as_str().to_owned())
    };
    let choices = |options: &[ChoiceOption]| {
        options
            .iter()
            .map(|option| GatewayChoiceOption {
                option_id: option.option_id.get(),
                label: option.label.as_str().to_owned(),
            })
            .collect::<Vec<_>>()
    };
    match field {
        QuestionField::Text {
            field_id,
            label,
            description,
            required,
        } => GatewayQuestionField::Text {
            field_id: field_id.get(),
            label: text(label),
            description: about(description),
            required: *required,
        },
        QuestionField::Number {
            field_id,
            label,
            description,
            required,
        } => GatewayQuestionField::Number {
            field_id: field_id.get(),
            label: text(label),
            description: about(description),
            required: *required,
        },
        QuestionField::Boolean {
            field_id,
            label,
            description,
            required,
        } => GatewayQuestionField::Boolean {
            field_id: field_id.get(),
            label: text(label),
            description: about(description),
            required: *required,
        },
        QuestionField::SingleChoice {
            field_id,
            label,
            description,
            required,
            options,
        } => GatewayQuestionField::SingleChoice {
            field_id: field_id.get(),
            label: text(label),
            description: about(description),
            required: *required,
            options: choices(options.as_slice()),
        },
        QuestionField::MultiChoice {
            field_id,
            label,
            description,
            required,
            selection,
        } => {
            let counts = selection.counts();
            GatewayQuestionField::MultiChoice {
                field_id: field_id.get(),
                label: text(label),
                description: about(description),
                required: *required,
                options: choices(selection.options()),
                // Central bounds both by 16 options; a wider count cannot be stored.
                min: u8::try_from(*counts.start()).unwrap_or(u8::MAX),
                max: u8::try_from(*counts.end()).unwrap_or(u8::MAX),
            }
        }
    }
}

/// Why the screen's answer is not one Central's shapes can carry.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the answer is not one Central can carry: {0}")]
pub struct UncarriableAnswer(pub String);

/// The screen's answer in Central's shapes, each number and id checked where it enters.
pub fn central_answer(answer: GatewayApprovalAnswer) -> Result<Answer, UncarriableAnswer> {
    let refused = |error: &dyn std::fmt::Display| UncarriableAnswer(error.to_string());
    match answer {
        GatewayApprovalAnswer::Approval { option_id } => Ok(Answer::Approval {
            option_id: OfferedOptionId::new(option_id).map_err(|error| refused(&error))?,
        }),
        GatewayApprovalAnswer::Question {
            answer: GatewayQuestionAnswer::Declined {},
        } => Ok(Answer::Question {
            answer: QuestionAnswer::Declined {},
        }),
        GatewayApprovalAnswer::Question {
            answer: GatewayQuestionAnswer::Answered { fields },
        } => {
            let fields = fields
                .into_iter()
                .map(|field| {
                    let value = match field.value {
                        GatewayFieldValue::SelectedOptions {
                            selected_option_ids,
                        } => QuestionAnswerValue::SelectedOptions {
                            selected_option_ids: selected_option_ids
                                .into_iter()
                                .map(OfferedOptionId::new)
                                .collect::<Result<_, _>>()
                                .map_err(|error| refused(&error))?,
                        },
                        GatewayFieldValue::Text { value } => QuestionAnswerValue::Text { value },
                        GatewayFieldValue::Number { value } => QuestionAnswerValue::Number {
                            value: QuestionNumber::new(value).map_err(|error| refused(&error))?,
                        },
                        GatewayFieldValue::Boolean { value } => {
                            QuestionAnswerValue::Boolean { value }
                        }
                    };
                    Ok(QuestionFieldAnswer {
                        field_id: QuestionFieldId::new(field.field_id)
                            .map_err(|error| refused(&error))?,
                        value,
                    })
                })
                .collect::<Result<Vec<_>, UncarriableAnswer>>()?;
            Ok(Answer::Question {
                answer: QuestionAnswer::Answered { fields },
            })
        }
    }
}

/// Central's answer to a decision, with the reason the screen shows when it was not saved.
#[must_use]
pub fn screen_decide_reply(reply: &ApprovalDecideReply) -> WireDecideReply {
    match reply {
        ApprovalDecideReply::SavedDecision { .. } => WireDecideReply::SavedDecision {},
        ApprovalDecideReply::AlreadyDecided { by, at } => WireDecideReply::AlreadyDecided {
            reason: format!(
                "Answered elsewhere: {} answered this request at {}",
                match by {
                    DecidedBy::Person { .. } => "a person",
                    DecidedBy::Session { .. } => "a session",
                },
                at.to_rfc3339()
            ),
        },
        ApprovalDecideReply::TooLate {} => WireDecideReply::TooLate {
            reason: "Too late: the request ended before this answer".to_owned(),
        },
        ApprovalDecideReply::Invalid { reason } => WireDecideReply::Invalid {
            reason: format!("Central refused the answer: {reason:?}"),
        },
        ApprovalDecideReply::NotVisible {} => WireDecideReply::NotVisible {
            reason: "The request is not one you may see".to_owned(),
        },
        ApprovalDecideReply::OperationConflict {} => WireDecideReply::OperationConflict {
            reason: "This decision's id was already used for a different answer".to_owned(),
        },
    }
}

#[cfg(test)]
#[path = "approval_wire_mapping_test.rs"]
mod tests;
