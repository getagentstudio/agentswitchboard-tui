use super::UNREPORTED_FOLDER;
use crate::{
    opencode_route_table::{Route, route},
    opencode_transport::session_info,
};
use futures_util::FutureExt;
use serde_json::{Value, json};
use std::path::Path;

fn answer(path: &str) -> Value {
    let (Route::Static(response)
    | Route::Catalog {
        initial: response, ..
    }) = route("GET", path)
    else {
        panic!("{path} is not a fixed answer")
    };
    let bytes = response.bytes().now_or_never().unwrap().unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

/// Catches a folder that holds real paths: OpenCode would draw `/work/a.rs` as `work/a.rs`.
/// Also catches two folders for one session, which OpenCode reads as two places.
#[test]
fn every_answer_names_one_folder_that_holds_no_real_path() {
    let session = serde_json::from_value(json!({"machineId":"m","sessionId":"s","title":"t"}));
    for folder in [
        session_info(&session.unwrap(), None)["location"]["directory"].clone(),
        answer("/api/location")["directory"].clone(),
        answer("/api/agent")["location"]["directory"].clone(),
        answer("/api/vcs")["location"]["directory"].clone(),
    ] {
        assert_eq!(folder, UNREPORTED_FOLDER);
    }
    for path in ["/", "/work/a.rs", "/Users/reader/a.rs", "/tmp/a.rs"] {
        let path = Path::new(path);
        assert_eq!(path.strip_prefix(UNREPORTED_FOLDER).unwrap_or(path), path);
    }
}

/// Catches an external editor started in a folder that doesn't exist. OpenCode starts it in the
/// project's folder.
#[test]
fn the_project_folder_exists() {
    let project = answer("/api/location")["project"].clone();
    assert_ne!(project["directory"], "/", "OpenCode skips this one");
    assert!(Path::new(project["directory"].as_str().unwrap()).is_dir());
    assert_eq!(project["directory"], project["canonical"]);
}

#[test]
fn project_identity_separates_machines_and_folders_without_a_synthetic_directory() {
    use super::{UNKNOWN_PROJECT, project_id};
    let id = project_id("desktop", "/work/book");
    assert_eq!(
        serde_json::from_str::<[String; 2]>(&id).unwrap(),
        ["/work/book", "desktop"]
    );
    assert_ne!(id, project_id("laptop", "/work/book"));
    assert_ne!(id, project_id("desktop", "/work/notes"));
    assert_eq!(project_id("desktop", UNREPORTED_FOLDER), UNKNOWN_PROJECT);
}

#[test]
fn listed_chat_uses_registration_time_and_no_folder_label() {
    let chat = serde_json::from_value(
        json!({"machineId":"m","sessionId":"s","title":"t","registeredAtMs":123456789}),
    )
    .unwrap();
    let row = session_info(&chat, None);
    assert_eq!(
        row["time"],
        json!({"created":123456789,"updated":123456789})
    );
    assert_eq!(row["location"]["directory"], "");
}
