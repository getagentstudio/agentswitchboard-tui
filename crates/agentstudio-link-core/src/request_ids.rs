//! Canonical identifiers accepted at the link and client boundaries.
use uuid::{Uuid, Variant};

pub(crate) fn is_uuid_v7(id: &Uuid) -> bool {
    id.get_version_num() == 7 && id.get_variant() == Variant::RFC4122
}

fn canonical(id: &str) -> Option<Uuid> {
    Uuid::try_parse(id)
        .ok()
        .filter(|value| value.to_string() == id)
}

pub fn uuid_v7(id: &str) -> bool {
    canonical(id).as_ref().is_some_and(is_uuid_v7)
}

pub fn valid_command_id(id: &str) -> bool {
    canonical(id).is_some_and(|value| {
        is_uuid_v7(&value)
            || (value.get_version_num() == 4 && value.get_variant() == Variant::RFC4122)
    })
}
