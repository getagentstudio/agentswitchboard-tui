//! A tool's raw input, read from the wire text so that every number keeps its recorded digits.
use crate::SanitizedText;
use serde::{
    Deserialize, Deserializer,
    de::{Error, MapAccess, Visitor},
};
use serde_json::value::RawValue;
use std::{borrow::Cow, fmt};

/// The input an agent gave a tool that has no action of its own in the published shape.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ProjectedToolInput {
    NotReported,
    /// The input did not fit the item; only its full size is kept.
    TooLarge {
        bytes: u64,
    },
    Value(ProjectedInputValue),
}

/// One JSON value of a tool's input. Fields keep the agent's order.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ProjectedInputValue {
    Null,
    Bool(bool),
    /// The number's own digits. No float conversion can round them.
    Number(String),
    Text(SanitizedText),
    List(Vec<ProjectedInputValue>),
    Fields(Vec<(SanitizedText, ProjectedInputValue)>),
}

impl ProjectedInputValue {
    fn read(raw: &RawValue) -> serde_json::Result<Self> {
        let text = raw.get();
        Ok(match text.as_bytes().first() {
            Some(b'{') => Self::Fields(
                serde_json::from_str::<RawFields>(text)?
                    .0
                    .into_iter()
                    .map(|(key, value)| Ok((SanitizedText::sanitize(&key), Self::read(value)?)))
                    .collect::<serde_json::Result<_>>()?,
            ),
            Some(b'[') => Self::List(
                serde_json::from_str::<Vec<&RawValue>>(text)?
                    .into_iter()
                    .map(Self::read)
                    .collect::<serde_json::Result<_>>()?,
            ),
            Some(b'"') => Self::Text(SanitizedText::sanitize(&serde_json::from_str::<String>(
                text,
            )?)),
            Some(b't' | b'f') => Self::Bool(serde_json::from_str(text)?),
            Some(b'n') => Self::Null,
            Some(b'-' | b'0'..=b'9') => Self::Number(text.to_owned()),
            _ => return Err(serde_json::Error::custom("not a JSON value")),
        })
    }
}

/// An object's fields in the order they were written.
struct RawFields<'a>(Vec<(String, &'a RawValue)>);

/// Approval input in source order, including repeated names. Strings are decoded,
/// other values retain their JSON spelling. The screen must escape both columns.
/// For non-objects or invalid input, show the original text instead.
#[must_use]
pub fn approval_input_members(json: &str) -> Option<Vec<(String, Cow<'_, str>)>> {
    let RawFields(fields) = serde_json::from_str(json).ok()?;
    Some(
        fields
            .into_iter()
            .map(|(name, raw)| {
                let text = raw.get();
                let value = if text.starts_with('"') {
                    serde_json::from_str::<String>(text)
                        .map(Cow::Owned)
                        .unwrap_or(Cow::Borrowed(text))
                } else {
                    Cow::Borrowed(text)
                };
                (name, value)
            })
            .collect(),
    )
}

impl<'de> Deserialize<'de> for RawFields<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Fields;
        impl<'de> Visitor<'de> for Fields {
            type Value = RawFields<'de>;
            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut fields = Vec::new();
                while let Some(field) = map.next_entry()? {
                    fields.push(field);
                }
                Ok(RawFields(fields))
            }
        }
        deserializer.deserialize_map(Fields)
    }
}

#[derive(Deserialize)]
struct ItemText<'a> {
    #[serde(borrow)]
    body: BodyText<'a>,
}
#[derive(Deserialize)]
struct BodyText<'a> {
    #[serde(borrow)]
    body: CallBodyText<'a>,
}
#[derive(Deserialize)]
struct CallBodyText<'a> {
    #[serde(borrow)]
    call: CallText<'a>,
}
#[derive(Deserialize)]
struct CallText<'a> {
    #[serde(borrow)]
    action: ActionText<'a>,
}
#[derive(Deserialize)]
struct ActionText<'a> {
    #[serde(borrow)]
    input: InputText<'a>,
}
#[derive(Deserialize)]
struct InputText<'a> {
    #[serde(borrow)]
    value: &'a RawValue,
}

/// The input value inside one tool item's own text.
pub(crate) fn recorded_input(item: &str) -> serde_json::Result<ProjectedInputValue> {
    let item: ItemText<'_> = serde_json::from_str(item)?;
    ProjectedInputValue::read(item.body.body.call.action.input.value)
}

#[cfg(test)]
#[path = "tool_input_test.rs"]
mod tests;
