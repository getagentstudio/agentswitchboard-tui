//! Subscription startup and a first submission have independent executors.
use super::*;
pub(super) struct AfterSubmission {
    inner: Arc<DelayedLists>,
    accepted: watch::Sender<bool>,
}
impl AfterSubmission {
    pub(super) fn new(inner: Arc<DelayedLists>) -> Self {
        Self {
            inner,
            accepted: watch::channel(false).0,
        }
    }
}
impl Transport for AfterSubmission {
    fn route(&self, url: Url) -> Url {
        self.inner.route(url)
    }
    fn endpoint(&self, url: Url, auth: Option<&Auth>) -> (Url, Option<Auth>) {
        self.inner.endpoint(url, auth)
    }
    fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
        Box::pin(async move {
            let event = request.url.path() == "/api/event";
            let prompt = request.method == "POST" && request.url.path().ends_with("/prompt");
            if event {
                self.accepted
                    .subscribe()
                    .wait_for(|ready| *ready)
                    .await
                    .map_err(|_| "submission closed".to_owned())?;
                eprintln!("opening delayed event stream");
            }
            let result = self.inner.send(request).await?;
            if prompt && result.status == 200 {
                eprintln!("prompt accepted");
                self.accepted.send_replace(true);
            }
            Ok(result)
        })
    }
}
#[test]
fn first_picture_receipt_precedes_event_subscription() {
    exercise(Order::LateEvents, false);
}

#[test]
fn retry_picture_receipt_precedes_event_subscription() {
    exercise(Order::LateRetry, false);
}
