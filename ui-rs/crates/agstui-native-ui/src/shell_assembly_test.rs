use super::mount_with_transport;
use adapter_api::{
    client::Auth,
    memory::{Memory, Route as MemoryRoute},
    transport::{BoxFuture, Request, Response, Transport},
};
use agstui_switchboard_plugin::{
    PluginHandle, ScreenSnapshot, SwitchboardPluginState, with_bound_state,
};
use opencode_tui::{Route, Tui, dialogs::settings, terminal::pane::Pane};
use opentui::{App, widget::Container};
use serde_json::json;
use std::{
    cell::{Cell, RefCell},
    net::TcpListener,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};
use url::Url;

const WATCHDOG: Duration = Duration::from_secs(5);

struct LoopbackTransport {
    base: Url,
    http: Memory,
}

impl Transport for LoopbackTransport {
    fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
        self.http.send(request)
    }

    fn endpoint(&self, _: Url, _: Option<&Auth>) -> (Url, Option<Auth>) {
        (self.base.clone(), None)
    }

    // PTY attachment uses route() on the prepared WebSocket URL, unlike client MCP.
    fn route(&self, mut url: Url) -> Url {
        url.set_host(self.base.host_str()).unwrap();
        url.set_port(self.base.port()).unwrap();
        url
    }
}

fn pty_routes() -> Memory {
    let info = json!({
        "id": "pty-1", "title": "Terminal", "command": "/bin/sh", "args": [], "cwd": "/",
        "status": "running", "pid": 42, "sessionID": "ses_a", "foregroundProcess": null,
        "size": {"cols": 80, "rows": 24}, "output": {"head": 0, "tail": 0}
    });
    Memory::new(vec![
        MemoryRoute::json(
            "GET",
            "/api/experimental/persistent-pty/pty-1/snapshot",
            200,
            &json!({"data": {"info": info, "text": "", "checkpoint": "", "cursor": {"x": 0, "y": 0}}}),
        ),
        MemoryRoute::json(
            "POST",
            "/api/experimental/persistent-pty/pty-1/connect-token",
            200,
            &json!({"data": {"ticket": "fixture", "expires_in": 30}}),
        ),
    ])
}

fn observe_mounted_shell(exercise: impl FnOnce(&App, &Tui) -> String) -> String {
    // App::run tears down an app-owned runtime before the listener can join.
    // Let the shell borrow the test's runtime through the final accept check.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let _entered = runtime.enter();
    let app = App::headless(Default::default()).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let transport = Arc::new(LoopbackTransport {
        base: format!("http://{}", listener.local_addr().unwrap())
            .parse()
            .unwrap(),
        http: pty_routes(),
    });
    let accepted = AtomicBool::new(false);
    let proxy = app.proxy();
    let observation = thread::scope(|scope| {
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        scope.spawn(|| {
            runtime.block_on(async {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                tokio::select! {
                    biased;
                    connection = listener.accept() => {
                        accepted.store(true, Ordering::SeqCst);
                        drop(connection.unwrap());
                        let _ = proxy.quit();
                    }
                    _ = stopped => {}
                }
            });
        });
        let handle =
            PluginHandle::new(SwitchboardPluginState::new(ScreenSnapshot::default, |_| {}));
        let result = with_bound_state(handle, || {
            let tui = mount_with_transport(&app, transport, Route::Home).unwrap();
            let result = exercise(&app, &tui);
            tui.plugins.deactivate_all();
            result
        });
        drop(stop);
        result
    });
    assert!(
        !accepted.load(Ordering::SeqCst),
        "mounted shell dialed loopback: {observation}"
    );
    observation
}

struct McpFailures(mpsc::Sender<String>);

impl log::Log for McpFailures {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() == log::Level::Debug
    }

    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) {
            let message = record.args().to_string();
            if message.contains("client MCP connection failed:") {
                let _ = self.0.send(message);
            }
        }
    }

    fn flush(&self) {}
}

#[test]
fn mounted_client_mcp_refuses_without_dialing() {
    let (sender, failures) = mpsc::channel();
    log::set_boxed_logger(Box::new(McpFailures(sender))).unwrap();
    log::set_max_level(log::LevelFilter::Debug);
    let failure = observe_mounted_shell(|_, tui| {
        settings::update(tui, |value| {
            settings::set_path(value, &["experimental", "client-mcp"], json!(true));
        });
        failures
            .recv_timeout(WATCHDOG)
            .expect("missing mounted client MCP result")
    });
    assert!(failure.contains("client MCP disabled"), "{failure}");
}

#[test]
fn mounted_terminal_refuses_without_dialing() {
    let failure = observe_mounted_shell(|app, tui| {
        let pane = Pane::new(tui, "pty-1");
        // Only the pane paints here, so any text is its connection result.
        app.root().clear().add(pane.root());
        let rendered = Rc::new(RefCell::new(String::new()));
        let output = rendered.clone();
        app.on_headless_frame(move |cx, frame| {
            let text = (0..frame.height).map(|y| frame.row(y)).collect::<String>();
            if !text.trim().is_empty() {
                output.replace(text.trim().to_owned());
                cx.quit();
            }
        });
        let timed_out = Rc::new(Cell::new(false));
        let expired = timed_out.clone();
        app.set_timeout(WATCHDOG, move |cx| {
            expired.set(true);
            cx.quit();
        });
        app.clone().run().unwrap();
        pane.dispose();
        assert!(
            !timed_out.get(),
            "no mounted PTY result before watchdog timeout"
        );
        rendered.take()
    });
    assert!(failure.contains("remote PTY disabled"), "{failure}");
}
