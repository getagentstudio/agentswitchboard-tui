//! Session catalogs, whole settings request checks and replies for the native picker.
use super::relay_server;
use serde_json::{Value, json};

#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Choice {
    Mode,
    AmbiguousAgent,
    Model,
    Effort,
    Unsupported,
    Unlisted,
    Late,
    Open,
    DefaultModel,
    DefaultMode,
    PickAgain,
    SecondDraft,
    Default,
    OfferedDefault,
    ReportedDefault,
    Legacy,
}
fn target() -> Value {
    json!({"sessionId": relay_server::SESSION,"endpoint":{"endpointId":"codex-local","serviceId":"00000000-0000-0000-0000-000000000001"}})
}
pub(super) struct Peer {
    proxy: opentui::app::AppProxy,
    choice: Choice,
    pub(super) settings: usize,
    pub(super) prompts: usize,
}
impl Peer {
    pub(super) fn new(choice: Choice, proxy: opentui::app::AppProxy) -> Self {
        Self {
            proxy,
            choice,
            settings: 0,
            prompts: 0,
        }
    }
}
impl relay_server::Script for Peer {
    fn take_hold(&mut self) -> bool {
        false
    }
    fn reply(&mut self, name: &str, args: &Value) -> Option<Value> {
        let effort = if self.choice == Choice::Unlisted {
            "future"
        } else if self.choice == Choice::ReportedDefault
            || (self.choice == Choice::OfferedDefault && self.settings > 0)
        {
            "default"
        } else {
            "high"
        };
        let current = if self.choice == Choice::Unsupported && self.settings > 0 {
            json!({"model":"opus-id","mode":"code","effort":"medium"})
        } else {
            json!({"model":"sonnet-id","mode":"code","effort":effort})
        };
        let all = ["default", "low", "medium", "high", "xhigh", "max"];
        let efforts = if self.choice == Choice::Default {
            &all[1..]
        } else {
            &all[..]
        };
        let opus = if self.choice == Choice::Unsupported {
            &all[..3]
        } else {
            efforts
        };
        // Two distinct mode IDs have the same displayed name. The agent
        // switch must refuse before the model step can contact the Router.
        let mut modes = vec![
            json!({"id":"code","name":"Code"}),
            json!({"id":"plan","name":"Plan"}),
        ];
        if self.choice == Choice::AmbiguousAgent {
            modes.push(json!({"id":"other","name":"Plan"}));
        }
        match name {
            "session_approvals_list" => Some(json!({"status":"ready","items":[]})),
            "session_capabilities" if self.choice == Choice::Legacy => Some(
                json!({"status":"ready","capabilities":{"agentName":"Claude","agentVersion":"1","agentProgram":"claude","remoteWorkingDirectory":"/demo","supportsCreate":true,"supportsEffortInPrompt":true,"supportsSkills":false,"supportsSlashCommands":false,"supportsFileSearch":false,"supportsAttachments":false,"supportsStructuredStaging":false}}),
            ),
            "session_capabilities" => Some(
                json!({"agentProgram":"claude","state":"loaded","workingDirectory":"/demo","current":current,
                "models":[{"id":"sonnet-id","name":"Sonnet 4","efforts":efforts},{"id":"opus-id","name":"Opus","efforts":opus}],
                "modes":modes,"skills":[],"commands":[],
                "attachments":{"mediaTypes":[],"maxBytes":0,"maxCount":32,"measured":false},
                "can":{"changeSettings":{"yes":true},"attach":{"yes":true},"findFiles":{"yes":true},"fork":{"yes":true},"compact":{"yes":true}}}),
            ),
            "session_settings_change" => {
                self.settings += 1;
                assert_eq!(self.settings, 1);
                if self.choice == Choice::OfferedDefault {
                    assert_eq!(
                        args,
                        &json!({"target":target(),"model":null,"mode":null,"effort":"default"})
                    );
                    return Some(
                        json!({"current":{"model":"sonnet-id","mode":"code","effort":"default"},"applied":{"effort":"default"}}),
                    );
                }
                let (field, value) = match self.choice {
                    Choice::Mode | Choice::DefaultMode => ("mode", "plan"),
                    Choice::Model | Choice::Unsupported | Choice::DefaultModel => {
                        ("model", "opus-id")
                    }
                    Choice::Effort | Choice::PickAgain | Choice::SecondDraft => ("effort", "low"),
                    _ => panic!("unexpected change"),
                };
                let mut expected = json!({"target":target(),"model":null,"mode":null});
                expected[field] = value.into();
                if matches!(self.choice, Choice::DefaultModel | Choice::DefaultMode) {
                    expected["effort"] = "default".into();
                }
                assert_eq!(args, &expected);
                if self.choice == Choice::Unsupported {
                    return Some(
                        json!({"current":{"model":"opus-id","mode":"code","effort":"medium"},"applied":{"model":"opus-id"}}),
                    );
                }
                Some(
                    json!({"current":current,"applied":{},"refused":{"setting":field,"reason":"agentRefused","detail":""}}),
                )
            }
            "session_command_submit" => {
                self.prompts += 1;
                assert_eq!(args["request"]["action"]["parts"][0]["text"], "go");
                assert!(
                    self.proxy
                        .send(relay_server::PromptSeen(self.prompts))
                        .is_ok()
                );
                Some(
                    json!({"commandId":args["request"]["requestId"],"outcome":{"kind":"onRecord","receipt":1}}),
                )
            }
            _ => None,
        }
    }
}
