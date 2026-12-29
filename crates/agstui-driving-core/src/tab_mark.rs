use agentstudio_gateway_contract::session_activity::Activity;
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TabMark {
    Running,
    Waiting,
    Done,
    Idle,
    Unknown,
    Elsewhere,
}
impl TabMark {
    pub fn label(self) -> &'static str {
        match self {
            Self::Waiting => "needs you",
            Self::Running => "running",
            Self::Done => "done",
            Self::Idle => "",
            Self::Unknown => "state not known",
            Self::Elsewhere => "not followed here",
        }
    }
    pub fn after(self, answer: Activity) -> Self {
        match answer {
            Activity::Running {
                waiting: Some(1..), ..
            } => Self::Waiting,
            Activity::Running { .. } => Self::Running,
            Activity::Idle if matches!(self, Self::Running | Self::Waiting | Self::Done) => {
                Self::Done
            }
            Activity::Idle => Self::Idle,
            Activity::Unknown => Self::Unknown,
        }
    }
}
