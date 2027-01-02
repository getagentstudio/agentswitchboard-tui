//! The scripted source's fixture file: saved turns, live batches published one per signal,
//! and read timing that lets a check hold page reads and searches open.

use std::{collections::HashMap, time::Duration};

use serde::Deserialize;
use serde_json::value::RawValue;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FixtureFile {
    #[serde(default)]
    pub client_scenario: ClientScenario,
    pub turns: Vec<RecordedTurnEntry>,
    /// Each batch is published as live items on one publish signal, in order.
    #[serde(default)]
    pub live_script: Vec<Vec<Box<RawValue>>>,
    #[serde(default)]
    pub timing: ReadTiming,
}

#[derive(Deserialize)]
pub struct RecordedTurnEntry {
    pub sequence: u64,
    pub item: Box<RawValue>,
}

/// How long the scripted source holds each read before answering. A held read ends at once
/// when it is cancelled.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReadTiming {
    #[serde(default)]
    pub page_read_delay_ms: u64,
    /// Per search words: how long that search is held.
    #[serde(default)]
    pub search_delay_ms: HashMap<String, u64>,
}

impl ReadTiming {
    pub fn page_delay(&self) -> Duration {
        Duration::from_millis(self.page_read_delay_ms)
    }

    pub fn search_delay(&self, words: &str) -> Duration {
        Duration::from_millis(self.search_delay_ms.get(words).copied().unwrap_or(0))
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum ClientScenario {
    #[default]
    Standard,
    AccountSwitch,
    AccountStalled,
    AccountRollback,
    OneWorkspace,
    EmptyMachine,
    BackgroundTabs,
    StartRefused,
    AnswerLost,
    Legacy,
    Codex,
    CodexNoLog,
    SettingRefused,
    AttachmentRefused,
    UploadPaused,
    UploadCutOff,
    UploadNotLoaded,
    Antigravity,
    LostFinalize,
    ExpiredReturn,
    #[cfg(any(test, feature = "fixture-gateway"))]
    Gate0Showcase,
}
