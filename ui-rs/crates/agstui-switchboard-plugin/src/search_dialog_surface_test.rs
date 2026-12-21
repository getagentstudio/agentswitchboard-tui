use super::NAME;
use crate::{
    PluginAction, ScreenSnapshot,
    fixture::{Fixture, active, text},
};
use agentstudio_gateway_contract::session_read_wire::SearchReply;
use serde_json::json;

#[test]
fn search_rejects_late_results_and_jumps_to_the_selected_match() {
    let fixture = Fixture::new(ScreenSnapshot {
        active: Some(active()),
        ..Default::default()
    });
    for query in ["earlier", "word"] {
        fixture.event(NAME, json!({"type":"change","node":"query","text":query}));
        fixture.key(NAME, "enter");
        assert!(
            matches!(fixture.actions.try_recv(),Ok(PluginAction::Search{arguments,..}) if arguments.words.as_str()==query)
        );
    }
    let state = fixture.handle.state();
    state.finish_search(1, Err("late".into()));
    assert!(text(&fixture.view(NAME, (32, 24))).contains("Searching..."));
    let hits = ["one", "two"].map(|id| {
        json!({
            "target":active().target,
            "hit":{"historyId":"h","itemId":id,"place":"3","revision":"4"},
            "matchedField":"userMessage","snippet":format!("\x1b[31m{id}")
        })
    });
    state.finish_search(
        2,
        Ok(serde_json::from_value(json!({"kind":"ok","hits":hits,"truncated":false})).unwrap()),
    );
    let rows = text(&fixture.view(NAME, (32, 24)));
    assert!(!rows.contains("Reload live tail") && !rows.contains('\x1b'));
    fixture.key(NAME, "down");
    fixture.key(NAME, "enter");
    assert!(
        matches!(fixture.actions.try_recv(),Ok(PluginAction::Around{hit,..}) if hit.item_id=="two")
    );
    fixture
        .screen
        .lock()
        .unwrap()
        .active
        .as_mut()
        .unwrap()
        .newer_trimmed = true;
    assert!(text(&fixture.view(NAME, (48, 12))).contains("Reload live tail  Ctrl+L"));
    fixture.key(NAME, "ctrl+o");
    assert!(
        matches!(fixture.actions.try_recv(),Ok(PluginAction::NewestThroughHit{hit,..}) if hit.item_id=="two")
    );
}

#[test]
fn empty_reply_and_failure_render_distinctly() {
    let fixture = Fixture::new(ScreenSnapshot {
        active: Some(active()),
        ..Default::default()
    });
    for (generation, reply, label) in [
        (
            1,
            Ok(SearchReply::Ok {
                hits: vec![],
                truncated: false,
            }),
            "No matches",
        ),
        (2, Err("offline".into()), "Error: offline"),
    ] {
        fixture.event(NAME, json!({"type":"submit","node":"query","text":"hello"}));
        fixture.handle.state().finish_search(generation, reply);
        assert!(text(&fixture.view(NAME, (48, 12))).contains(label));
    }
}
