pub use agentstudio_gateway_core::session::recorded_history::{
    SavedItem, Window, items_as_of, messages_newest_first, newest_window, searchable_text,
    snippet_around,
};
#[cfg(test)]
#[path = "fixture_history_test.rs"]
mod tests;
