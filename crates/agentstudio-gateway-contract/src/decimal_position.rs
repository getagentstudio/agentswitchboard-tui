//! An exact unsigned position written as decimal text, shared by the read wire and inspect.

use std::{borrow::Cow, fmt, str::FromStr};

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

/// An exact unsigned position written as decimal text, like the adopted `IssuedPosition`
/// and `ItemOrder`, so a 64-bit value never loses precision in a JavaScript reader.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct DecimalPosition(pub u64);

impl fmt::Display for DecimalPosition {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl FromStr for DecimalPosition {
    type Err = &'static str;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let canonical = text == "0" || (!text.starts_with('0') && !text.is_empty());
        if !canonical || !text.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err("position must be canonical decimal digits");
        }
        text.parse::<u64>()
            .map(Self)
            .map_err(|_| "position exceeds 64 bits")
    }
}

impl Serialize for DecimalPosition {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for DecimalPosition {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(de::Error::custom)
    }
}

impl JsonSchema for DecimalPosition {
    fn schema_name() -> Cow<'static, str> {
        "DecimalPosition".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "string",
            "minLength": 1,
            "maxLength": 20,
            "pattern": "^(0|[1-9][0-9]*)$"
        })
    }
}
