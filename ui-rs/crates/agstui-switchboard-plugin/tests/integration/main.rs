//! A desktop consumer driving the same callbacks and transport as the UI.
#[cfg(test)]
mod daily_controls;
#[cfg(test)]
mod gateway_fixture;
#[cfg(test)]
mod plugin_host;
#[cfg(test)]
mod queue_actions;

#[cfg(test)]
mod native_controls {
    use super::{gateway_fixture, plugin_host};
    use adapter_api::{
        generated::SessionID,
        transport::{Request, Response, Transport},
    };
    use agentstudio_gateway_contract::local_approval_wire::{
        ApprovalDecideReply, GatewayApprovalAnswer,
    };
    use agentstudio_test_support::ManualLinkClock;
    use agstui_opencode_transport::{ProjectionStoreBridge, SearchJump, SwitchboardTransport};
    use agstui_switchboard_plugin::{
        PluginAction, PluginHandle, ScreenSnapshot, SwitchboardPluginState, plugin,
        with_bound_state,
    };
    use futures_util::StreamExt;
    use gateway_fixture::{Gateway, payload};
    use opencode_plugin_abi::{Registered, interact::Handled, types::V2Event};
    use plugin_host::{Desktop, GRIDS, view_text};
    use serde_json::{Value, json};
    use std::{
        collections::BTreeMap,
        sync::{
            Arc,
            atomic::{AtomicU64, Ordering},
            mpsc,
        },
    };
    use url::Url;

    const PICKER: &str = "switchboard.sessions";
    const APPROVALS: &str = "switchboard.approvals";
    const SEARCH: &str = "switchboard.search";

    async fn request(
        transport: &SwitchboardTransport,
        path: &str,
        body: Option<Value>,
    ) -> Response {
        let url = Url::parse(&format!("http://switchboard.invalid/api/{path}")).unwrap();
        transport
            .send(Request {
                method: if body.is_some() { "POST" } else { "GET" },
                url,
                headers: vec![],
                body: body.map(|v| v.to_string().into()),
            })
            .await
            .unwrap()
    }

    fn snapshot(transport: &SwitchboardTransport) -> ScreenSnapshot {
        let mut screen = transport.with_driving_core(ScreenSnapshot::from_core);
        transport.with_projection(|p| screen.apply_projection(p));
        if let Some(active) = screen.active.as_mut() {
            active.connection = transport.connection();
        }
        screen
    }

    async fn event(stream: &mut Response) -> V2Event {
        let data = stream.body.next().await.unwrap().unwrap();
        let frame = std::str::from_utf8(&data)
            .unwrap()
            .strip_prefix("data: ")
            .unwrap();
        serde_json::from_str(frame).unwrap()
    }

    fn check_scroll(host: &Desktop, registry: &Registered) {
        for grid in GRIDS {
            host.key(registry, APPROVALS, "home");
            let mut lines = BTreeMap::new();
            for _ in 0..50 {
                let view = host.render(registry, APPROVALS, grid);
                assert!(view_text(&view).contains("Allow once"));
                assert!(!view_text(&view).contains("Allow always"));
                assert_eq!(
                    view_text(view.children().last().unwrap()),
                    "← → choose · Esc close"
                );
                for row in view.children() {
                    if let Some(index) = row.id().unwrap().strip_prefix("line-")
                        && let Some(agent) = view_text(row).strip_prefix("│ ")
                    {
                        lines.insert(index.parse::<usize>().unwrap(), agent.to_owned());
                    }
                }
                host.key(registry, APPROVALS, "pagedown");
            }
            assert_eq!(
                lines.into_values().collect::<String>(),
                "Read".to_owned() + &payload().replace('\n', "")
            );
        }
    }

    #[tokio::test]
    async fn native_controls_drive_one_attached_session() {
        tokio::task::LocalSet::new()
            .run_until(drive_desktop())
            .await;
    }

    fn desktop_transport() -> (Arc<Gateway>, Arc<SwitchboardTransport>) {
        let gateway = Arc::new(Gateway::default());
        let serial = AtomicU64::new(1);
        let transport = Arc::new(
            SwitchboardTransport::new(
                gateway.clone(),
                Arc::new(ManualLinkClock::new()),
                Arc::new(move || {
                    format!(
                        "00000000-0000-7000-8000-{:012x}",
                        serial.fetch_add(1, Ordering::SeqCst)
                    )
                }),
                Default::default(),
            )
            .unwrap(),
        );
        (gateway, transport)
    }

    #[tokio::test]
    async fn a_large_directory_fits_and_real_lag_keeps_the_live_question() {
        for count in [72, 81, 83, 84] {
            let (gateway, transport) = desktop_transport();
            gateway.directory_rows.store(count, Ordering::SeqCst);
            let mut events = request(&transport, "event", None).await;
            event(&mut events).await;
            assert!(transport.refresh_sessions().await);
            assert!(transport.open_session("ses_demo").await);
            assert_eq!(
                request(&transport, "session/ses_demo/message", None)
                    .await
                    .status,
                200
            );
            let update = event(&mut events).await;
            assert_eq!(update.tag(), "switchboard.sessions.updated");
            // One directory now fits. Stop consuming through more than 64
            // separate updates to exercise a real lag independently of row count.
            for _ in 0..65 {
                assert!(transport.refresh_sessions().await);
            }
            let lag = event(&mut events).await;
            assert_eq!(lag.tag(), "switchboard.events.lagged");
            let handle = PluginHandle::new(SwitchboardPluginState::from_transport(
                transport.clone(),
                snapshot,
                |_, _| {},
            ));
            let host = Desktop::default();
            let mut registry = Registered::new(plugin().id, None);
            with_bound_state(handle, || (plugin().setup)(&mut registry.setup_with(&host))).unwrap();
            host.deliver(&registry, &lag);
            assert!(!host.status(&registry, (120, 36)).contains("Reconnect"));
            transport.refresh_approvals().await;
            host.wake(&registry);
            let labels = host.status(&registry, (120, 36));
            assert!(
                labels.contains("asks:") && !labels.contains("Reconnect"),
                "{count}: {labels}"
            );
            host.open(&registry, "approvals", APPROVALS);
            let question = view_text(&host.render(&registry, APPROVALS, (120, 36)));
            assert!(
                question.contains("What release label should I use?")
                    && !question.contains("connection is lost"),
                "{question}"
            );
            registry.dispose(Some(&host));
        }
    }

    #[tokio::test]
    async fn undo_during_a_running_turn_stages_only_a_rewind() {
        let (gateway, transport) = desktop_transport();
        assert!(transport.refresh_sessions().await);
        assert!(transport.open_session("ses_demo").await);
        assert_eq!(
            request(&transport, "session/ses_demo/message", None)
                .await
                .status,
            200
        );
        let mut events = request(&transport, "event", None).await;
        assert_eq!(event(&mut events).await.tag(), "server.connected");
        assert_eq!(event(&mut events).await.tag(), "switchboard.turn.changed");
        let running_turn = || snapshot(&transport).active.unwrap().running_turn_id;
        assert_eq!(running_turn().as_deref(), Some("turn-A"));

        let handle = PluginHandle::new(SwitchboardPluginState::from_transport(
            transport.clone(),
            snapshot,
            |_, _| panic!("undo must not send a direct plugin action"),
        ));
        let mut host = Desktop::default();
        host.route = opencode_plugin_abi::Route::Session {
            id: "ses_demo".into(),
        };
        host.fetches.replace(Some(vec![]));
        let mut registry = Registered::new(plugin().id, None);
        with_bound_state(handle, || (plugin().setup)(&mut registry.setup_with(&host))).unwrap();

        let (binding, run) = registry
            .layers()
            .iter()
            .find_map(|(layer, run)| {
                layer
                    .keys
                    .iter()
                    .find(|key| key.command.as_deref() == Some("session.undo"))
                    .map(|key| (key, run))
            })
            .expect("session.undo must override the stock interrupt-and-wait path");
        let key =
            serde_json::from_value(json!({"type":"key","key":"u","bind":binding.name})).unwrap();
        assert_eq!(run(&host, &key), Handled::Consume);
        let commands = host.dispatched.take();
        assert_eq!(commands, ["switchboard.rewind"]);
        assert_eq!(host.command(&registry, &commands[0]), Handled::Consume);
        let requests = host.fetches.take().unwrap();
        let [fetch] = requests.as_slice() else {
            panic!("expected only the rewind request, got {requests:?}");
        };
        assert_eq!(fetch.method, "POST");
        assert_eq!(fetch.path, "/api/session/ses_demo/revert/stage");
        let response = transport
            .send(Request {
                method: "POST",
                url: Url::parse(&format!("http://switchboard.invalid{}", fetch.path)).unwrap(),
                headers: vec![],
                body: fetch.body.as_ref().map(|body| body.to_string().into()),
            })
            .await
            .unwrap();

        assert_eq!(response.status, 409);
        let refusal: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
        assert_eq!(refusal["error"], "Undo isn't available for this agent yet.");
        assert_eq!(
            *gateway.submitted_actions.lock().unwrap(),
            [json!({"kind":"rewindSession"})]
        );
        assert!(gateway.turn.lock().unwrap().is_none());
        assert_eq!(running_turn().as_deref(), Some("turn-A"));
        registry.dispose(Some(&host));
    }

    async fn drive_desktop() {
        let (gateway, transport) = desktop_transport();
        let mut store = ProjectionStoreBridge::local(transport.clone()).unwrap();
        let (tx, rx) = mpsc::channel();
        let now = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let tick = now.clone();
        let handle = PluginHandle::new(
            SwitchboardPluginState::from_transport(
                transport.clone(),
                snapshot,
                move |_, action| tx.send(action).unwrap(),
            )
            .with_clock(move || tick.load(Ordering::SeqCst)),
        );
        let host = Desktop::default();
        let mut registry = Registered::new(plugin().id, None);
        with_bound_state(handle.clone(), || {
            (plugin().setup)(&mut registry.setup_with(&host))
        })
        .unwrap();

        store
            .data()
            .client()
            .session_list(&Default::default())
            .await
            .unwrap();
        assert_eq!(host.command(&registry, PICKER), Handled::Consume);
        assert!(matches!(rx.try_recv(), Ok(PluginAction::ShowSessions)));
        let agstui_driving_core::SessionListViewState::Loaded {
            generation,
            sessions,
            partial,
            ..
        } = handle.picker_snapshot().sessions
        else {
            panic!("missing picker list")
        };
        assert!(partial);
        assert!(handle.open_painted_session(generation, &sessions[0]));
        let PluginAction::Focus(selected) = rx.try_recv().unwrap() else {
            panic!("missing focus")
        };
        assert_eq!(selected.session_id, "ses_demo");
        let session = SessionID::from(selected.session_id.as_str());
        store.open(session.clone()).await.unwrap();
        gateway.empty_next_list.store(true, Ordering::SeqCst);
        assert_eq!(
            request(&transport, "permission/request", None).await.status,
            200
        );
        host.open(&registry, "approvals", APPROVALS);
        let PluginAction::RefreshApprovals(target, generation) = rx.try_recv().unwrap() else {
            panic!("did not request the latest list")
        };
        assert_eq!(target.session_id, "ses_demo");
        assert!(
            view_text(&host.render(&registry, APPROVALS, (48, 12))).contains("Loading approvals")
        );
        transport
            .refresh_visible_approvals(&target, generation)
            .await;
        handle.state().finish_approval_check(&target);
        assert!(view_text(&host.render(&registry, APPROVALS, (48, 12))).contains("Allow once"));
        host.key(&registry, APPROVALS, "escape");
        host.open(&registry, "approvals", APPROVALS);
        assert!(
            rx.try_recv().is_err(),
            "known list must not ask Central again"
        );
        assert!(view_text(&host.render(&registry, APPROVALS, (48, 12))).contains("Allow once"));
        host.opened.take();
        host.command(&registry, APPROVALS);
        assert_eq!(host.opened.borrow().as_deref(), Some(APPROVALS));
        assert!(
            rx.try_recv().is_err(),
            "palette must reuse the same ready list"
        );
        check_scroll(&host, &registry);
        now.store(700, Ordering::SeqCst);
        let approvals = registry
            .surfaces()
            .iter()
            .find(|surface| surface.name == APPROVALS)
            .unwrap();
        assert!(approvals.layers.iter().any(|layer| layer.any));
        assert!(
            approvals
                .layers
                .iter()
                .all(|layer| layer.keys.iter().all(|binding| binding.key != "w"))
        );
        approvals.handler.as_ref().unwrap()(
            &host,
            &serde_json::from_value(serde_json::json!({"type":"key","key":"w"})).unwrap(),
        );
        assert!(rx.try_recv().is_err());
        host.key(&registry, APPROVALS, "down");
        host.key(&registry, APPROVALS, "enter");
        let PluginAction::Decide { key, answer } = rx.try_recv().unwrap() else {
            panic!("missing decision")
        };
        assert_eq!(answer, GatewayApprovalAnswer::Approval { option_id: 4 });
        assert_ne!(
            transport
                .submit_answer(key.clone(), answer.clone(), None)
                .await,
            Some(ApprovalDecideReply::SavedDecision {})
        );
        assert!(view_text(&host.render(&registry, APPROVALS, (48, 12))).contains("Retry decision"));
        host.key(&registry, APPROVALS, "down");
        host.key(&registry, APPROVALS, "enter");
        let PluginAction::RetryPendingDecision(pending) = rx.try_recv().unwrap() else {
            panic!("missing retry")
        };
        assert_eq!(pending.key, key);
        assert_eq!(pending.answer, answer);
        assert_eq!(
            transport
                .submit_answer(
                    pending.key,
                    pending.answer,
                    Some(pending.operation_id.clone())
                )
                .await,
            Some(ApprovalDecideReply::SavedDecision {})
        );
        {
            let decisions = gateway.decisions.lock().unwrap();
            assert_eq!(decisions.len(), 2);
            assert_eq!(decisions[0], decisions[1]);
            assert_eq!(decisions[1].operation_id, pending.operation_id);
            assert_eq!(decisions[1].answer, answer);
        }
        host.wake(&registry);
        assert!(
            host.opened.borrow().is_none(),
            "a saved final decision closes the box"
        );

        let draft = "  original\nprompt  ";
        assert_eq!(
            request(
                &transport,
                "session/ses_demo/prompt",
                Some(json!({"text":draft}))
            )
            .await
            .status,
            502
        );
        for grid in GRIDS {
            let status = host.status(&registry, grid);
            assert!(!status.contains("Restore composer") && !status.contains("Check status"));
            assert!(!status.contains("Interrupt turn"));
        }
        host.wake(&registry);
        host.command(&registry, "switchboard.restore_composer");
        assert_eq!(host.composer.borrow().as_deref(), Some(draft));
        host.command(&registry, "switchboard.check_status");
        let PluginAction::CheckCommandStatus(args) = rx.try_recv().unwrap() else {
            panic!("missing poll")
        };
        assert_eq!(args.command_id, gateway.sent.lock().unwrap()[0]);
        transport.backend().command_status(args).await.unwrap();
        assert_eq!(gateway.sent.lock().unwrap().len(), 1);
        assert_eq!(
            host.command(&registry, "switchboard.interrupt"),
            Handled::Pass
        );

        let mut events = request(&transport, "event", None).await;
        assert_eq!(event(&mut events).await.tag(), "server.connected");
        let turn = event(&mut events).await;
        assert_eq!(turn.tag(), "switchboard.turn.changed");
        assert!(!host.command_enabled("switchboard.interrupt"));
        assert!(!host.status(&registry, (32, 24)).contains("Interrupt turn"));
        host.deliver(&registry, &turn);
        assert!(host.command_enabled("switchboard.interrupt"));
        // The running turn also reaches OpenCode's own status, which drives OSC 7501.
        assert_eq!(event(&mut events).await.tag(), "session.execution.started");
        assert!(!host.status(&registry, (32, 24)).contains("Interrupt turn"));
        host.command(&registry, "switchboard.interrupt");
        let PluginAction::Interrupt { target, turn_id } = rx.try_recv().unwrap() else {
            panic!("missing interrupt")
        };
        assert_eq!(turn_id, "turn-A");
        assert_eq!(
            host.command(&registry, "switchboard.interrupt"),
            Handled::Pass
        );
        let interrupt = format!("session/{}/interrupt", target.session_id);
        assert_eq!(
            request(&transport, &interrupt, Some(json!({"take_back":true})))
                .await
                .status,
            409
        );
        assert!(gateway.turn.lock().unwrap().is_none());
        transport.interrupt_turn(&target, &turn_id).await;
        assert_eq!(gateway.turn.lock().unwrap().as_ref(), Some(&turn_id));
        handle.state().finish_interrupt(&target, &turn_id);
        gateway.finish_follow.notify_one();
        let ended = event(&mut events).await;
        assert_eq!(ended.tag(), "switchboard.observation.ended");
        let before_wake = host.status(&registry, (48, 12));
        assert!(before_wake.contains("Connection lost"));
        assert!(before_wake.contains("Connection lost"), "{before_wake}");
        assert!(!host.command_enabled("switchboard.reconnect"));
        assert_eq!(
            host.command(&registry, "switchboard.reconnect.tap"),
            Handled::Consume
        );
        assert!(matches!(rx.try_recv(),Ok(PluginAction::Reconnect(t)) if t==target));
        let (_, palette) = registry
            .layers()
            .iter()
            .find(|(layer, _)| layer.keys.iter().any(|b| b.key == "ctrl+p"))
            .unwrap();
        let key = serde_json::from_value(serde_json::json!({"type":"key","key":"ctrl+p"})).unwrap();
        assert_eq!(palette(&host, &key), Handled::Pass);
        assert!(host.command_enabled("switchboard.reconnect"));
        host.deliver(&registry, &ended);
        assert!(host.status(&registry, (48, 12)).contains("Connection lost"));
        host.command(&registry, "switchboard.reconnect");
        assert!(matches!(rx.try_recv(),Ok(PluginAction::Reconnect(t)) if t==target));
        let before = gateway.pages.load(Ordering::SeqCst);
        store.data().message_invalidate(&session);
        store.data().message_sync(&session).await.unwrap();
        assert_eq!(gateway.pages.load(Ordering::SeqCst), before + 1);
        assert!(
            host.status(&registry, (48, 12)).contains("Connection lost"),
            "a page alone must not restore the follow"
        );

        assert!(transport.retry_lost(&target));
        while event(&mut events).await.tag() != "switchboard.observation.restored" {}
        assert!(!host.status(&registry, (48, 12)).contains("Connection lost"));
        host.open(&registry, "search", SEARCH);
        host.input(&registry, SEARCH, "needle");
        let PluginAction::Search {
            generation,
            arguments,
        } = rx.try_recv().unwrap()
        else {
            panic!("missing search")
        };
        let reply = transport.backend().search(arguments).await.unwrap();
        handle.state().finish_search(generation, Ok(reply));
        for grid in GRIDS {
            let search = view_text(&host.render(&registry, SEARCH, grid));
            assert!(search.contains("matched snippet") && !search.contains("Reload live tail"));
        }
        host.key(&registry, SEARCH, "enter");
        let PluginAction::Around { target: found, hit } = rx.try_recv().unwrap() else {
            panic!("missing jump")
        };
        assert_eq!(found, target);
        store.jump(SearchJump::Around(hit)).await.unwrap();
        assert_eq!(
            store.data().state().messages(&session)[0].id(),
            "saved:book:item:m1"
        );
        host.open(&registry, "search", SEARCH);
        for grid in GRIDS {
            assert!(!host.status(&registry, grid).contains("Reload live tail"));
            assert!(!view_text(&host.render(&registry, SEARCH, grid)).contains("Reload live tail"));
        }
        host.wake(&registry);
        host.command(&registry, "switchboard.jump_latest");
        assert!(matches!(rx.try_recv(),Ok(PluginAction::JumpLatest(t)) if t==target));
        // Around is a fresh cut without a previous cursor. The store can
        // consider it current even while the projection has a newer edge.
        let before = gateway.pages.load(Ordering::SeqCst);
        store.data().message_invalidate(&session);
        store.data().message_latest(&session).await.unwrap();
        host.wake(&registry);
        assert_eq!(gateway.pages.load(Ordering::SeqCst), before + 1);
        assert_eq!(
            store.data().state().messages(&session)[0].id(),
            "saved:book:item:m2"
        );
        for grid in GRIDS {
            assert!(!host.status(&registry, grid).contains("Reload live tail"));
            assert!(!view_text(&host.render(&registry, SEARCH, grid)).contains("Reload live tail"));
        }
        assert_eq!(
            host.command(&registry, "switchboard.jump_latest"),
            Handled::Pass
        );
        store.detach();
        registry.dispose(Some(&host));
    }
}
