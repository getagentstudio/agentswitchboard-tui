//! Router replies and wire assertions for the native attachment scenarios.
use super::*;

fn stage(session: &str, id: &Value, received: usize) -> Value {
    json!({"kind":"staging","stageId":id,"address":{"machineId":WORKSPACE,"sessionId":session,"attachmentGeneration":1},"receivedBytes":received,"expiresAtMs":600000})
}
fn stored(id: &Value, bytes: usize) -> Value {
    json!({"kind":"attachmentStored","attachmentId":id,"bytes":bytes,"expiresAtMs":600000})
}
impl relay_server::Script for Peer {
    fn queued(&self) -> bool {
        matches!(self.case, Case::TakeBack | Case::ExpiredReturn)
    }
    fn take_hold(&mut self) -> bool {
        std::mem::take(&mut self.hold)
    }
    fn reply(&mut self, name: &str, args: &Value) -> Option<Value> {
        if self.case == Case::HomeRetry {
            eprintln!(
                "retry peer {name} child={}",
                args["target"]["sessionId"] == "ses_child"
            );
        }
        let session = if self.creates == 2 {
            "ses_second"
        } else if self.creates > 0 {
            "ses_child"
        } else {
            SESSION
        };
        let encoded = if self.case == Case::Large {
            LARGE_IMAGE.as_str()
        } else if self.creates > 0 {
            SCREENSHOT
        } else {
            "YWJj"
        };
        let endpoint =
            json!({"endpointId":"codex-local","serviceId":"00000000-0000-0000-0000-000000000001"});
        match name {
            "session_list" if self.case == Case::Home && self.creates == 0 => Some(
                json!({"sessions":[{"sessionId":SESSION,"machineId":"desktop","title":"Native test","workspaceId":WORKSPACE,"endpoint":endpoint}],
                "machines":[{"machineId":"desktop","thisMac":false,"reachable":true,"endpoints":[endpoint]}],
                "workspaces":[{"workspaceId":WORKSPACE}]}),
            ),
            "session_list" if self.creates > 0 => Some(
                json!({"sessions":[{"sessionId":SESSION,"machineId":"desktop","title":"Native test","workspaceId":WORKSPACE,"endpoint":endpoint},{"sessionId":session,"machineId":"desktop","title":"Created session","workspaceId":WORKSPACE,"endpoint":endpoint}]}),
            ),
            "session_start_options"
                if matches!(self.case, Case::Home | Case::HomeRetry | Case::HomeClear) =>
            {
                Some(
                    json!({"agents":[{"agentProgram":"claude","endpoint":endpoint,"modes":[],"models":[],"catalogue":"none"}],"folders":["/demo"],"foldersTruncated":false}),
                )
            }
            "session_focus" if self.creates > 0 => {
                self.returned_to_previous |= args["target"]["sessionId"] == SESSION;
                None
            }
            "session_create" => {
                self.creates += 1;
                let created = if self.creates == 2 {
                    "ses_second"
                } else {
                    "ses_child"
                };
                Some(
                    json!({"status":"created","target":{"endpoint":endpoint,"sessionId":created},"centralSessionId":args["operationId"],"providerEndpoint":endpoint}),
                )
            }
            "session_approvals_list" => Some(json!({"status":"ready","items":[]})),
            "session_capabilities" if self.case == Case::Older => {
                Some(json!({"kind":"olderRouter"}))
            }
            "session_capabilities" => {
                let attach = if self.case == Case::Refuse {
                    json!({"no":"agentCannot"})
                } else {
                    json!({"no":"notLoaded"})
                };
                let limit = if self.case == Case::TooLarge {
                    2
                } else {
                    10 * 1024 * 1024
                };
                let (agent, types) = if self.case == Case::Two {
                    ("antigravity", json!(["image/png", "application/pdf"]))
                } else {
                    ("claude", json!(["image/png"]))
                };
                Some(
                    json!({"agentProgram":agent,"state":"notLoaded","workingDirectory":"/demo","current":{},
                    "models":[],"modes":[],"skills":[],"commands":[],
                    "attachments":{"mediaTypes":types,"maxBytes":limit,"maxCount":32,"measured":true},
                    "can":{"changeSettings":{"yes":true},"attach":attach,"findFiles":{"yes":true},"fork":{"yes":true},"compact":{"yes":true}}}),
                )
            }
            "session_attachment_begin" => {
                let id = &args["requestId"];
                let index = self.begins.len();
                assert_eq!(args["target"]["sessionId"], session);
                self.begins.push(id.as_str()?.to_owned());
                assert_eq!(
                    args["name"],
                    if index == 1 && self.case == Case::Two {
                        "paper.pdf"
                    } else {
                        "one.png"
                    }
                );
                assert_eq!(args["encodedLen"], encoded.len());
                assert!(args["sha256Hex"] == opencode_util::hash::sha256_hex(encoded.as_bytes()));
                if self.case == Case::Lost && index > 0 {
                    assert_eq!(self.begins[0], self.begins[1]);
                    return Some(stored(id, 3));
                }
                Some(stage(session, id, 0))
            }
            "session_attachment_append" => {
                self.appends += 1;
                self.hold = matches!(self.case, Case::Escape | Case::CtrlC);
                if self.case == Case::CutOff {
                    return Some(
                        json!({"kind":"cancelled","address":{"machineId":WORKSPACE,"sessionId":SESSION,"attachmentGeneration":1},"stageId":args["stageId"]}),
                    );
                }
                let offset = usize::try_from(args["offset"].as_u64()?).ok()?;
                let end=(offset+agentstudio_gateway_contract::session_commands_ext_wire::ATTACHMENT_PIECE_BYTES).min(encoded.len());
                assert_eq!(args["piece"], encoded.get(offset..end)?);
                Some(stage(session, &args["stageId"], end))
            }
            "session_attachment_finalize" => {
                if matches!(self.case, Case::HomeRetry | Case::HomeClear) && self.appends == 1 {
                    return Some(json!({"kind":"refused"}));
                }
                self.stored.push(args["stageId"].as_str()?.into());
                if self.case == Case::Lost {
                    return Some(json!({"kind":"unavailable","reason":"storeUnavailable"}));
                }
                Some(stored(
                    &args["stageId"],
                    if self.case == Case::Large {
                        LARGE_BYTES
                    } else if self.creates > 0 {
                        70
                    } else {
                        3
                    },
                ))
            }
            "session_attachment_cancel" => {
                self.cancels += 1;
                if let Some(proxy) = &self.events {
                    let _ = proxy.send(CancelSeen);
                }
                Some(
                    json!({"kind":"cancelled","address":{"machineId":WORKSPACE,"sessionId":SESSION,"attachmentGeneration":1},"stageId":args["stageId"]}),
                )
            }
            "session_command_submit" if self.queued() => {
                self.submits += 1;
                let request = &args["request"];
                assert_eq!(request["action"]["kind"], "pullBackQueued");
                let mut file = json!({"kind":"attachment","attachmentId":WORKSPACE,"name":"one.png","mediaType":"image/png","bytes":3});
                if self.case == Case::ExpiredReturn {
                    file["expiresAtMs"] = json!(0);
                }
                Some(
                    json!({"commandId":request["requestId"],"outcome":{"kind":"onRecord","receipt":1},
                    "routerReply":{"kind":"answered","ending":{"kind":"queueChanged","change":{"kind":"pulledBack","parts":[
                        {"kind":"text","text":"recovered text"},file
                    ]}}}}),
                )
            }
            "session_command_submit" => {
                self.submits += 1;
                let request = &args["request"];
                assert_eq!(args["target"]["sessionId"], session);
                if self.case == Case::HomeRetry {
                    eprintln!("retry peer submitted to created chat");
                }
                assert_eq!(
                    request["action"]["kind"],
                    if self.case == Case::Queue {
                        "queuePrompt"
                    } else {
                        "autoPrompt"
                    }
                );
                let parts = request["action"]["parts"].as_array()?;
                assert_eq!(parts.len(), self.stored.len() + 1);
                if self.case == Case::HomeClear {
                    assert_eq!(session, "ses_second");
                    assert_eq!(parts[0]["text"], "fresh");
                } else {
                    assert!(parts[0]["text"].as_str()?.contains("describe"));
                }
                for (file, id) in parts.iter().skip(1).zip(&self.stored) {
                    assert_eq!(file, &json!({"kind":"attachment","attachmentId":id}));
                }
                if let Some(proxy) = &self.events {
                    let _ = proxy.send(relay_server::PromptSeen(self.submits));
                }
                Some(
                    json!({"commandId":request["requestId"],"outcome":{"kind":"onRecord","receipt":1}}),
                )
            }
            _ => None,
        }
    }
}
