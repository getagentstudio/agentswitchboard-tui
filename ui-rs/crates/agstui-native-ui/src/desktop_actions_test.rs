use super::SearchOnItsWay;
use opentui::app::App;
use std::{sync::mpsc, time::Duration};

const WATCHDOG: Duration = Duration::from_secs(5);

struct Running(&'static str, mpsc::Sender<&'static str>);
impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.1.send(self.0);
    }
}

/// Catches a search whose request goes on after a newer one took its place, or after the
/// words changed.
#[test]
fn a_newer_search_and_a_cancel_each_drop_the_request_before() {
    crate::shell_schedule::one_worker!();
    let app = App::headless(Default::default()).unwrap();
    crate::shell_schedule::schedule_ui(&app);
    let (ended, endings) = mpsc::channel();
    let search = SearchOnItsWay::default();
    let request = |words| {
        let running = Running(words, ended.clone());
        app.spawn(
            async move {
                let _running = running;
                std::future::pending::<()>().await
            },
            |_, ()| panic!("a dropped search answered"),
        )
    };
    search.replace(Some(request("build")));
    assert!(endings.try_recv().is_err(), "nothing came after it yet");
    search.replace(Some(request("builds")));
    assert_eq!(endings.recv_timeout(WATCHDOG), Ok("build"));
    assert!(endings.try_recv().is_err(), "the newer search goes on");
    search.replace(None);
    assert_eq!(endings.recv_timeout(WATCHDOG), Ok("builds"));
}
