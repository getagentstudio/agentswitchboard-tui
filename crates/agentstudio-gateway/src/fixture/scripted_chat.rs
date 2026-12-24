//! The first publish signal advances the main script while a side answer waits.
//! The next releases that answer without consuming another scripted batch.
use super::{DrivingCall, Mutex, SessionSourceError, Value};
use tokio::sync::oneshot;

#[derive(Default)]
pub(super) struct ChatHold(Mutex<Option<Phase>>);

enum Phase {
    BeforeUpdate(oneshot::Sender<()>),
    AfterUpdate(oneshot::Sender<()>),
}

impl Phase {
    fn active(&self) -> bool {
        match self {
            Self::BeforeUpdate(sender) | Self::AfterUpdate(sender) => !sender.is_closed(),
        }
    }
}

impl ChatHold {
    pub(super) async fn wait_for_script(
        &self,
        call: &DrivingCall,
    ) -> Result<(), SessionSourceError> {
        let DrivingCall::Submit { request, .. } = call else {
            return Ok(());
        };
        let Some(action) = request.get("action") else {
            return Ok(());
        };
        if action.get("kind").and_then(Value::as_str) != Some("sideChat")
            || !action
                .get("question")
                .and_then(Value::as_str)
                .is_some_and(|text| text.starts_with("[hold]"))
        {
            return Ok(());
        }
        let (release, wait) = oneshot::channel();
        {
            let mut phase = self.0.lock().map_err(|_| SessionSourceError::Unavailable)?;
            if phase.as_ref().is_some_and(Phase::active) {
                return Err(SessionSourceError::Unavailable);
            }
            *phase = Some(Phase::BeforeUpdate(release));
        }
        eprintln!("fixture-side-chat-held");
        wait.await.map_err(|_| SessionSourceError::Unavailable)
    }

    pub(super) fn advance(&self) -> bool {
        let mut phase = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match phase.take().filter(Phase::active) {
            Some(Phase::BeforeUpdate(sender)) => {
                *phase = Some(Phase::AfterUpdate(sender));
                false
            }
            Some(Phase::AfterUpdate(sender)) => {
                let released = sender.send(()).is_ok();
                if released {
                    eprintln!("fixture-side-chat-released");
                }
                released
            }
            None => false,
        }
    }
}
