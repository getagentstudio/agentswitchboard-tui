//! The foreground chat owns one connection. A closed relay cannot redial.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LossCause {
    Link,
    Router,
    Relay,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ChatConnection {
    #[default]
    Live,
    Lost {
        since: u64,
        cause: LossCause,
    },
    Returning {
        since: u64,
    },
}
impl ChatConnection {
    pub fn live(self) -> bool {
        self == Self::Live
    }
    pub fn relay_closed(self) -> bool {
        matches!(
            self,
            Self::Lost {
                cause: LossCause::Relay,
                ..
            }
        )
    }
    pub fn since(self) -> Option<u64> {
        match self {
            Self::Live => None,
            Self::Lost { since, .. } | Self::Returning { since } => Some(since),
        }
    }
    pub fn lose(&mut self, at: u64, cause: LossCause) {
        if self.relay_closed() {
            return;
        }
        let since = self.since().unwrap_or(at);
        let cause = match (*self, cause) {
            (Self::Lost { cause, .. }, LossCause::Link) => cause,
            _ => cause,
        };
        *self = Self::Lost { since, cause };
    }
    pub fn returning(&mut self, at: u64) {
        if !self.relay_closed() {
            *self = Self::Returning {
                since: self.since().unwrap_or(at),
            };
        }
    }
    pub fn local_time(self, convert: impl FnOnce(u64) -> u64) -> Self {
        match self {
            Self::Live => Self::Live,
            Self::Lost { since, cause } => Self::Lost {
                since: convert(since),
                cause,
            },
            Self::Returning { since } => Self::Returning {
                since: convert(since),
            },
        }
    }
}
