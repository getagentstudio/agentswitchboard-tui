use super::{empty_mac, first_start, send, setup_with_backend};
use crate::opencode_transport::tests::get;
use agentstudio_test_support::{ReachTracker, campaign_settings};
use hegel::{Hegel, generators as draw};
use serde_json::json;

const LEFT: &str = "01938a3e-7c2d-7a11-8b22-334455667741";
const RIGHT: &str = "01938a3e-7c2d-7a11-8b22-334455667742";

#[test]
fn project_history_keeps_the_next_start_on_the_selected_folder() {
    let mut reach = ReachTracker::new(&[
        "box",
        "typed",
        "inherited",
        "workspace",
        "machine",
        "late",
        "pending",
    ]);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    Hegel::new(|case| {
        let actions = (0..12)
            .map(|_| case.draw(draw::integers::<u8>().max_value(6)))
            .collect::<Vec<_>>();
        runtime.block_on(async {
            let (t, backend) = setup_with_backend(empty_mac(false, true));
            assert!(t.refresh_sessions().await);
            let mut workspace = LEFT;
            let mut expected = "/typed";
            let choose =
                |workspace: &str, folder: &str| json!({"workspace":workspace,"folder":folder});
            assert_eq!(
                send(&t, "switchboard/folder", Some(choose(workspace, expected)))
                    .await
                    .status,
                200
            );
            let mut home = t.record_home(opencode_store::Location::new(expected.to_owned()));
            for action in actions {
                let rows = get(&t, "project").await;
                assert_eq!(rows[0]["canonical"], "/demo");
                assert!(rows[0].get("vcs").is_none());
                match action {
                    0 | 6 => {
                        if action == 6 {
                            let gate = std::sync::Arc::new(tokio::sync::Notify::new());
                            *backend.hold_options.lock().unwrap() = Some(gate.clone());
                            let mut pending =
                                std::pin::pin!(send(&t, "session", Some(first_start())));
                            assert!(futures_util::poll!(&mut pending).is_pending());
                            t.observe_home("/demo").unwrap();
                            gate.notify_one();
                            pending.await;
                            assert_eq!(
                                backend
                                    .starts
                                    .lock()
                                    .unwrap()
                                    .pop()
                                    .unwrap()
                                    .working_directory,
                                expected
                            );
                            reach.mark("pending");
                        } else {
                            t.observe_home("/demo").unwrap();
                            reach.mark("box");
                        }
                        expected = "/demo";
                    }
                    1 | 3 => {
                        if action == 3 {
                            workspace = if workspace == LEFT { RIGHT } else { LEFT };
                            reach.mark("workspace");
                        } else {
                            reach.mark("typed");
                        }
                        expected = "/typed";
                        assert_eq!(
                            send(&t, "switchboard/folder", Some(choose(workspace, expected)))
                                .await
                                .status,
                            200
                        );
                        t.observe_home(&home.directory).unwrap();
                        if action == 3 && home.directory != "/demo" {
                            assert!(t.observe_home("/demo").is_err());
                        }
                    }
                    2 => {
                        let inherited =
                            t.record_home(opencode_store::Location::new("/inherited".to_owned()));
                        t.observe_home(&inherited.directory).unwrap();
                        reach.mark("inherited");
                    }
                    4 => {
                        {
                            let mut state = t.lock();
                            let machine =
                                &mut state.selection.machines.as_mut().unwrap()[0].machine_id;
                            *machine = if machine == "m" { "other" } else { "m" }.into();
                        }
                        if home.directory != "/demo" {
                            assert!(t.observe_home("/demo").is_err());
                        }
                        reach.mark("machine");
                    }
                    _ => {
                        let gate = std::sync::Arc::new(tokio::sync::Notify::new());
                        *backend.hold_options.lock().unwrap() = Some(gate.clone());
                        let mut delayed = std::pin::pin!(send(&t, "project", None));
                        assert!(futures_util::poll!(&mut delayed).is_pending());
                        get(&t, "project").await;
                        gate.notify_one();
                        assert_eq!(delayed.await.status, 400);
                        t.observe_home(&home.directory).unwrap();
                        reach.mark("late");
                    }
                }
                assert_eq!(t.start_folder().as_deref(), Some(expected));
                home = t.record_home(opencode_store::Location::new(t.start_folder().unwrap()));
                send(&t, "session", Some(first_start())).await;
                let mut starts = backend.starts.lock().unwrap();
                assert_eq!(starts.len(), 1);
                let start = starts.pop().unwrap();
                assert_eq!(start.working_directory, expected);
                assert_eq!(start.workspace_id.as_deref(), Some(workspace));
                assert_eq!(home.directory, expected);
            }
        });
    })
    .settings(campaign_settings("project selection", 100))
    .run();
    reach.assert_all_reached();
}
