//! Staged far end for the screen-switching driver. Stdout is a private
//! control pipe carrying short-lived tickets. Never copy it into a run log.
use crate::{
    central_ticket_fixture::{Central, TICKET_TTL_MS, UTC_START_MS, workspace},
    cli_process_scene::{staged_daemon_config, uuid_of},
    fake_router_sessions::{FakeSession, SessionKeeping, message_item},
    fake_session_router::{FakeSessionRouter, RouterFaults},
    fixture_isolation::isolated_config,
    live_link_scene::{FORTY, QUIET},
    signed_process::{RunningProcess, diagnostic_key, peer_config, write_json},
};
use agentstudio_link_quiche::{LinkClock, SystemLinkClock, TokioLinkClock};
use rustix::process::Signal;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    io::{self, BufRead, Write},
    net::SocketAddr,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    sync::Arc,
};

const DEEP: &str = "s-deep";

#[derive(Deserialize, Debug, PartialEq)]
#[serde(tag = "cmd", rename_all = "snake_case", deny_unknown_fields)]
enum FarCommand {
    IssueTicket,
    HoldPages { hold: bool },
    PushLive { session: String, text: String },
    Append { session: String, text: String },
    Snapshot,
    StatsSignal,
    Quit,
}

fn write_reply(mut output: impl Write, reply: &Value) -> io::Result<()> {
    serde_json::to_writer(&mut output, reply)?;
    output.write_all(b"\n")?;
    output.flush()
}

fn issue_ticket(central: &Central, clock: &dyn LinkClock) -> (String, u64) {
    let now = clock.now_unix_ms();
    let ticket = central.ticket(&[workspace(0)], now);
    (
        String::from_utf8(ticket.as_bytes().to_vec()).unwrap(),
        now + TICKET_TTL_MS,
    )
}

struct FarSide {
    central: Central,
    router: FakeSessionRouter,
    daemon: RunningProcess,
    clock: TokioLinkClock,
    _directory: tempfile::TempDir,
}

impl FarSide {
    async fn start(program: PathBuf, bind: SocketAddr, clock: TokioLinkClock) -> (Self, Value) {
        let central = Central::new();
        let sessions = [(FORTY, 1, 40), (QUIET, 2, 3), (DEEP, 3, 620)]
            .into_iter()
            .map(|(id, index, count)| {
                FakeSession::new(id, index, Some(workspace(0)), SessionKeeping::Saved, count)
            })
            .collect::<Vec<_>>();
        let workspace_id = uuid_of(*workspace(0).as_bytes());
        let bindings = sessions
            .iter()
            .map(|s| (s.session_id.clone(), workspace_id))
            .collect();
        let router = FakeSessionRouter::start(
            sessions,
            central.router_checks(Arc::new(clock)),
            &central.machine_text(),
            RouterFaults::default(),
            clock,
        )
        .await;
        let directory = tempfile::tempdir().unwrap();
        let dir = directory.path();
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let config = staged_daemon_config(&central, router.address, dir, bindings, bind, None);
        isolated_config(&config);
        let path = dir.join("daemon.json");
        write_json(&path, &config);
        let mut daemon = RunningProcess::spawn(
            "agentstudio-daemon",
            &program,
            &["--config", path.to_str().unwrap()],
        );
        let settings = daemon.line_starting("daemon-quic-config ", &clock).await;
        let address = daemon
            .line_starting("daemon-ready addr=", &clock)
            .await
            .parse()
            .unwrap();
        let key = diagnostic_key(dir, address, 1, &central);
        let mut record = central.record(&key, 1, address);
        // Keep the fixture lifetime but move it from the fixed scene to live UTC.
        record.not_after_unix_ms = clock.now_unix_ms() + (record.not_after_unix_ms - UTC_START_MS);
        let (ticket, expiry) = issue_ticket(&central, &clock);
        let ready = json!({
            "event":"ready", "daemon_addr":address, "peer_record":peer_config(&record),
            "machine_id":config.machine_id, "organization_id":config.organization_id,
            "workspace_id":workspace_id, "ticket":ticket, "ticket_expires_at_ms":expiry,
            "daemon_quic_config":format!("daemon-quic-config {settings}")
        });
        (
            Self {
                central,
                router,
                daemon,
                clock,
                _directory: directory,
            },
            ready,
        )
    }

    fn publish(&self, session: &str, text: &str, live: bool) -> Value {
        if !matches!(session, FORTY | QUIET | DEEP) || text.is_empty() {
            return json!({"event":"error","reason":"invalid session or text"});
        }
        let order = u64::try_from(self.router.items(session).len()).unwrap() + 1;
        let epoch_us = self.clock.now_unix_ms() * 1000;
        if live {
            let end = text.char_indices().next_back().unwrap().0;
            let (opening, addition) = text.split_at(end);
            self.router.push_text(session, order, opening, addition);
            json!({"event":"pushed","epoch_us":epoch_us})
        } else {
            self.router.append(session, message_item(order, text));
            json!({"event":"appended","epoch_us":epoch_us})
        }
    }

    async fn reply(&mut self, command: FarCommand) -> Value {
        match command {
            FarCommand::IssueTicket => {
                let (ticket, expiry) = issue_ticket(&self.central, &self.clock);
                json!({"event":"ticket","ticket":ticket,"expires_at_ms":expiry})
            }
            FarCommand::HoldPages { hold } => {
                self.router.hold_pages(hold);
                json!({"event":"hold_pages","hold":hold})
            }
            FarCommand::PushLive { session, text } => self.publish(&session, &text, true),
            FarCommand::Append { session, text } => self.publish(&session, &text, false),
            FarCommand::Snapshot => {
                let snapshot = self.router.snapshot();
                json!({"event":"snapshot","page":snapshot.calls_of("page").len(),
                    "follow":snapshot.calls_of("follow").len(),
                    "admitted":snapshot.calls.iter().filter(|call| call.admitted).count(),
                    "open_follows":snapshot.open_follows, "holding_pages":snapshot.holding_pages})
            }
            FarCommand::StatsSignal | FarCommand::Quit => {
                let quit = command == FarCommand::Quit;
                self.daemon
                    .signal(if quit { Signal::TERM } else { Signal::USR2 });
                let stats = self
                    .daemon
                    .line_starting("daemon-stats ", &self.clock)
                    .await;
                let line = format!("daemon-stats {stats}");
                if quit {
                    let status = self.daemon.exit_status(&self.clock).await;
                    json!({"event":"quit","daemon_stats":line,"exit_status":status.code()})
                } else {
                    json!({"event":"stats","daemon_stats":line})
                }
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run via verify-two-mac-screen-switching.ts with signed artifacts"]
async fn signed_two_mac_far_side() {
    let program = PathBuf::from(std::env::var_os("TWO_MAC_DAEMON_BIN").unwrap());
    let bind = std::env::var("TWO_MAC_BIND_ADDR").unwrap().parse().unwrap();
    #[cfg(target_os = "macos")]
    {
        let requirement = concat!(
            "-R=anchor apple generic and certificate leaf[subject.OU] = \"974QD84WVC\"",
            " and certificate leaf[field.1.2.840.113635.100.6.1.13] exists"
        );
        assert!(
            std::process::Command::new("/usr/bin/codesign")
                .args(["--verify", "--strict", requirement])
                .arg(&program)
                .status()
                .unwrap()
                .success()
        );
    }
    let clock = TokioLinkClock::starting_now(SystemLinkClock::starting_now().now_unix_ms());
    let (mut side, ready) = FarSide::start(program, bind, clock).await;
    write_reply(io::stdout().lock(), &ready).unwrap();
    for line in io::stdin().lock().lines() {
        let line = line.unwrap();
        let Ok(command) = serde_json::from_str::<FarCommand>(&line) else {
            write_reply(
                io::stdout().lock(),
                &json!({"event":"error","reason":"invalid command"}),
            )
            .unwrap();
            continue;
        };
        let quit = command == FarCommand::Quit;
        let response = side.reply(command).await;
        write_reply(io::stdout().lock(), &response).unwrap();
        if quit {
            assert_eq!(response["exit_status"], 0);
            return;
        }
    }
    let response = side.reply(FarCommand::Quit).await;
    assert_eq!(response["exit_status"], 0);
}

#[test]
fn command_codec_and_fresh_ticket_response() {
    use agentstudio_link_quiche::ManualLinkClock;
    let commands = [
        (json!({"cmd":"issue_ticket"}), FarCommand::IssueTicket),
        (
            json!({"cmd":"hold_pages","hold":false}),
            FarCommand::HoldPages { hold: false },
        ),
        (
            json!({"cmd":"push_live","session":FORTY,"text":"a\nb"}),
            FarCommand::PushLive {
                session: FORTY.into(),
                text: "a\nb".into(),
            },
        ),
        (
            json!({"cmd":"append","session":DEEP,"text":"hi"}),
            FarCommand::Append {
                session: DEEP.into(),
                text: "hi".into(),
            },
        ),
        (json!({"cmd":"snapshot"}), FarCommand::Snapshot),
        (json!({"cmd":"stats_signal"}), FarCommand::StatsSignal),
        (json!({"cmd":"quit"}), FarCommand::Quit),
    ];
    for (wire, expected) in commands {
        assert_eq!(
            serde_json::from_value::<FarCommand>(wire).unwrap(),
            expected
        );
    }
    assert!(serde_json::from_str::<FarCommand>(r#"{"cmd":"hold_pages"}"#).is_err());
    let central = Central::new();
    let clock = ManualLinkClock::at_unix_ms(UTC_START_MS);
    let (first, expiry) = issue_ticket(&central, &clock);
    clock.advance(std::time::Duration::from_millis(TICKET_TTL_MS));
    let (ticket, next) = issue_ticket(&central, &clock);
    assert_ne!(expiry, next);
    assert!(ticket != first);
    let mut output = Vec::new();
    write_reply(
        &mut output,
        &json!({"event":"ticket","ticket":ticket,"expires_at_ms":next}),
    )
    .unwrap();
    assert_eq!(output.iter().filter(|&&b| b == b'\n').count(), 1);
    let reply: Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(reply["event"], "ticket");
    assert_eq!(reply["expires_at_ms"], UTC_START_MS + 2 * TICKET_TTL_MS);
    let checks = central.router_checks(Arc::new(clock));
    let bytes = agentstudio_link_wire::WorkspaceTicketBytes::new(
        reply["ticket"].as_str().unwrap().as_bytes().to_vec(),
    )
    .unwrap();
    assert!(checks.admits(&bytes, workspace(0)));
}
