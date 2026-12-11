// Generated from crates/agentstudio-gateway-contract/contract/local-frames.json by generate-contract.ts.
// Effect-free portable contract for OpenCode TUI plugins (R25). Do not edit by hand.

export type PluginLinkState = ({ readonly "kind": "connected" } | { readonly "asOfMs": number; readonly "kind": "reconnecting" } | { readonly "asOfMs": number; readonly "kind": "catchingUp" } | { readonly "asOfMs": number; readonly "kind": "lost"; readonly "reason": string });
export type PluginApprovalState = ({ readonly "kind": "none" } | { readonly "kind": "unavailable"; readonly "reason": string } | { readonly "count": number; readonly "kind": "waitingApproval"; readonly "message": string } | { readonly "count": number; readonly "kind": "waitingQuestion"; readonly "message": string });
export type PluginStatusRequest = { readonly "sessionId": string };
export type PluginStatusResponse = { readonly "approval": PluginApprovalState; readonly "driving"?: (PluginSessionDriving | null); readonly "link": PluginLinkState; readonly "staleSessionIds": readonly (string)[] };
export type PluginDrivingState = ({ readonly "kind": "idle" } | { readonly "count": number; readonly "kind": "sending" } | { readonly "count": number; readonly "kind": "mayHaveBeenSent"; readonly "message": string } | { readonly "kind": "stopping"; readonly "message": string } | { readonly "count": number; readonly "kind": "queued" });
export type PluginSessionDriving = { readonly "runningTurnId"?: (string | null); readonly "sessionId": string; readonly "state": PluginDrivingState };
export type PluginInterruptRequest = { readonly "sessionId": string; readonly "turnId": string };
export type PluginInterruptResponse = ({ readonly "kind": "stopRecorded" } | { readonly "kind": "stopping"; readonly "message": string } | { readonly "kind": "refused"; readonly "message": string });
export type PluginStaleEvent = { readonly "reason": string; readonly "refreshNow": boolean; readonly "sessionId": string };
export type PluginLoadKind = ("first" | "older");
export type PluginWitnessBeginEvent = { readonly "attachmentId": string; readonly "consumerId": string; readonly "generation": number; readonly "groupId": string; readonly "historyId": string; readonly "kind": PluginLoadKind; readonly "linkId": string; readonly "machineId": string; readonly "sessionId": string };
export type PluginWitnessAckRequest = { readonly "accepted": boolean; readonly "attachmentId": string; readonly "consumerId": string; readonly "generation": number; readonly "groupId": string; readonly "historyId": string; readonly "linkId": string; readonly "loadToken"?: (string | null); readonly "machineId": string; readonly "reason"?: (string | null); readonly "sessionId": string };
export type PluginWitnessAckResponse = { readonly "recorded": boolean };
export type PluginWitnessCheckEvent = { readonly "attachmentId": string; readonly "consumerId": string; readonly "expectDigest": string; readonly "generation": number; readonly "groupId"?: (string | null); readonly "historyId": string; readonly "linkId": string; readonly "machineId": string; readonly "markerNonce": string; readonly "rangeEnd": string; readonly "rangeStart": string; readonly "sessionId": string };
export type PluginWitnessAnswerRequest = { readonly "actualDigest": string; readonly "attachmentId": string; readonly "consumerId": string; readonly "detail"?: (string | null); readonly "generation": number; readonly "groupId"?: (string | null); readonly "historyId": string; readonly "linkId": string; readonly "machineId": string; readonly "markerNonce": string; readonly "matched": boolean; readonly "rangeEnd": string; readonly "rangeStart": string; readonly "sessionId": string };
export type PluginWitnessAnswerResponse = { readonly "accepted": boolean };
export type PluginFocusRequest = { readonly "sessionId": string };
export type PluginFocusResponse = { readonly "staleReload": boolean; readonly "switchNumber": number };
export type DecimalPosition = string;
export type SessionPosition = ({ readonly "event": DecimalPosition; readonly "historyId": string; readonly "kind": "savedHistory" } | { readonly "event": DecimalPosition; readonly "kind": "inMemoryRun"; readonly "routerRunId": string });
export type SearchHitRef = { readonly "historyId": string; readonly "itemId": string; readonly "place": DecimalPosition; readonly "revision": DecimalPosition };
export type SearchMatchedField = ("userMessage" | "assistantText" | "toolRequest");
export type HitMatch = ("unchanged" | "changed");
export type PluginSearchRequest = { readonly "generation": number; readonly "sessionId": string; readonly "words": string };
export type PluginSearchHit = { readonly "cut"?: (SessionPosition | null); readonly "depthAtCut"?: (number | null); readonly "hit": SearchHitRef; readonly "matchedField": SearchMatchedField; readonly "sessionId": string; readonly "snippet": string };
export type PluginSearchOutcome = ({ readonly "hits": readonly (PluginSearchHit)[]; readonly "kind": "hits"; readonly "truncated": boolean } | { readonly "kind": "superseded" } | { readonly "kind": "failed"; readonly "reason": string });
export type PluginSearchResponse = { readonly "generation": number; readonly "outcome": PluginSearchOutcome };
export type PluginHitContextRequest = { readonly "hit": SearchHitRef; readonly "sessionId": string };
export type PluginContextRole = ("user" | "assistant" | "notice");
export type PluginContextRow = { readonly "isHit": boolean; readonly "messageId": string; readonly "role": PluginContextRole; readonly "text": string };
export type PluginHitContextOutcome = ({ readonly "hit": HitMatch; readonly "kind": "context"; readonly "rows": readonly (PluginContextRow)[] } | { readonly "kind": "expired" } | { readonly "kind": "failed"; readonly "reason": string });
export type PluginHitContextResponse = { readonly "outcome": PluginHitContextOutcome };
export type PluginOpenHitRequest = { readonly "depthAtCut"?: (number | null); readonly "hit": SearchHitRef; readonly "sessionId": string; readonly "witnessedCutN"?: (DecimalPosition | null) };
export type PluginOpenHitOutcome = ({ readonly "kind": "armed"; readonly "loadToken": string; readonly "messageId": string } | { readonly "depth": number; readonly "kind": "tooDeep"; readonly "limit": number } | { readonly "kind": "refused"; readonly "reason": string });
export type PluginOpenHitResponse = { readonly "outcome": PluginOpenHitOutcome };
export type PluginSearchOpenEvent = ({ readonly "hitDepth": number; readonly "kind": "opened"; readonly "loadToken": string; readonly "messageId": string; readonly "sessionId": string } | { readonly "kind": "declinedTooDeep"; readonly "limit": number; readonly "loadToken": string; readonly "sessionId": string } | { readonly "kind": "retired"; readonly "loadToken": string; readonly "reason": string; readonly "sessionId": string });

export const pluginWireSchemas = {
  "PluginLinkState": {
    "oneOf": [
      {
        "type": "object",
        "properties": {
          "kind": {
            "type": "string",
            "const": "connected"
          }
        },
        "additionalProperties": false,
        "required": [
          "kind"
        ]
      },
      {
        "type": "object",
        "properties": {
          "asOfMs": {
            "type": "integer",
            "format": "uint64",
            "minimum": 0
          },
          "kind": {
            "type": "string",
            "const": "reconnecting"
          }
        },
        "additionalProperties": false,
        "required": [
          "kind",
          "asOfMs"
        ]
      },
      {
        "type": "object",
        "properties": {
          "asOfMs": {
            "type": "integer",
            "format": "uint64",
            "minimum": 0
          },
          "kind": {
            "type": "string",
            "const": "catchingUp"
          }
        },
        "additionalProperties": false,
        "required": [
          "kind",
          "asOfMs"
        ]
      },
      {
        "type": "object",
        "properties": {
          "asOfMs": {
            "type": "integer",
            "format": "uint64",
            "minimum": 0
          },
          "kind": {
            "type": "string",
            "const": "lost"
          },
          "reason": {
            "type": "string"
          }
        },
        "additionalProperties": false,
        "required": [
          "kind",
          "reason",
          "asOfMs"
        ]
      }
    ]
  },
  "PluginApprovalState": {
    "oneOf": [
      {
        "type": "object",
        "properties": {
          "kind": {
            "type": "string",
            "const": "none"
          }
        },
        "additionalProperties": false,
        "required": [
          "kind"
        ]
      },
      {
        "type": "object",
        "properties": {
          "kind": {
            "type": "string",
            "const": "unavailable"
          },
          "reason": {
            "type": "string"
          }
        },
        "additionalProperties": false,
        "required": [
          "kind",
          "reason"
        ]
      },
      {
        "type": "object",
        "properties": {
          "count": {
            "type": "integer",
            "format": "uint32",
            "minimum": 0
          },
          "kind": {
            "type": "string",
            "const": "waitingApproval"
          },
          "message": {
            "type": "string"
          }
        },
        "additionalProperties": false,
        "required": [
          "kind",
          "count",
          "message"
        ]
      },
      {
        "type": "object",
        "properties": {
          "count": {
            "type": "integer",
            "format": "uint32",
            "minimum": 0
          },
          "kind": {
            "type": "string",
            "const": "waitingQuestion"
          },
          "message": {
            "type": "string"
          }
        },
        "additionalProperties": false,
        "required": [
          "kind",
          "count",
          "message"
        ]
      }
    ]
  },
  "PluginStatusRequest": {
    "type": "object",
    "properties": {
      "sessionId": {
        "type": "string"
      }
    },
    "additionalProperties": false,
    "required": [
      "sessionId"
    ]
  },
  "PluginStatusResponse": {
    "type": "object",
    "properties": {
      "approval": {
        "oneOf": [
          {
            "type": "object",
            "properties": {
              "kind": {
                "type": "string",
                "const": "none"
              }
            },
            "additionalProperties": false,
            "required": [
              "kind"
            ]
          },
          {
            "type": "object",
            "properties": {
              "kind": {
                "type": "string",
                "const": "unavailable"
              },
              "reason": {
                "type": "string"
              }
            },
            "additionalProperties": false,
            "required": [
              "kind",
              "reason"
            ]
          },
          {
            "type": "object",
            "properties": {
              "count": {
                "type": "integer",
                "format": "uint32",
                "minimum": 0
              },
              "kind": {
                "type": "string",
                "const": "waitingApproval"
              },
              "message": {
                "type": "string"
              }
            },
            "additionalProperties": false,
            "required": [
              "kind",
              "count",
              "message"
            ]
          },
          {
            "type": "object",
            "properties": {
              "count": {
                "type": "integer",
                "format": "uint32",
                "minimum": 0
              },
              "kind": {
                "type": "string",
                "const": "waitingQuestion"
              },
              "message": {
                "type": "string"
              }
            },
            "additionalProperties": false,
            "required": [
              "kind",
              "count",
              "message"
            ]
          }
        ]
      },
      "driving": {
        "description": "The driving of the session on the screen (M4), once the screen shows one.",
        "anyOf": [
          {
            "description": "Where the screen's commands for one session stand, and the turn the Router named as\nrunning in it (`R46`, `R48`). The plugin shows the state in its status bar and counts\ninterrupt presses only against `running_turn_id`.",
            "type": "object",
            "properties": {
              "runningTurnId": {
                "description": "The Router's own id for the running turn; absent while none runs or none is named yet\n(after a reconnect, until the observation names it again).",
                "type": [
                  "string",
                  "null"
                ]
              },
              "sessionId": {
                "type": "string"
              },
              "state": {
                "description": "The screen's commands for one session, most pressing first (`R44`, `R46`, `R48`).",
                "oneOf": [
                  {
                    "type": "object",
                    "properties": {
                      "kind": {
                        "type": "string",
                        "const": "idle"
                      }
                    },
                    "additionalProperties": false,
                    "required": [
                      "kind"
                    ]
                  },
                  {
                    "description": "Commands on their way to the Router, not yet answered.",
                    "type": "object",
                    "properties": {
                      "count": {
                        "type": "integer",
                        "format": "uint32",
                        "minimum": 0
                      },
                      "kind": {
                        "type": "string",
                        "const": "sending"
                      }
                    },
                    "additionalProperties": false,
                    "required": [
                      "kind",
                      "count"
                    ]
                  },
                  {
                    "description": "Commands whose fate is unknown: never resent by themselves, asked about by id.",
                    "type": "object",
                    "properties": {
                      "count": {
                        "type": "integer",
                        "format": "uint32",
                        "minimum": 0
                      },
                      "kind": {
                        "type": "string",
                        "const": "mayHaveBeenSent"
                      },
                      "message": {
                        "type": "string"
                      }
                    },
                    "additionalProperties": false,
                    "required": [
                      "kind",
                      "count",
                      "message"
                    ]
                  },
                  {
                    "description": "A stop sent for the running turn and not confirmed stopped.",
                    "type": "object",
                    "properties": {
                      "kind": {
                        "type": "string",
                        "const": "stopping"
                      },
                      "message": {
                        "type": "string"
                      }
                    },
                    "additionalProperties": false,
                    "required": [
                      "kind",
                      "message"
                    ]
                  },
                  {
                    "description": "Prompts in the session's waiting list.",
                    "type": "object",
                    "properties": {
                      "count": {
                        "type": "integer",
                        "format": "uint32",
                        "minimum": 0
                      },
                      "kind": {
                        "type": "string",
                        "const": "queued"
                      }
                    },
                    "additionalProperties": false,
                    "required": [
                      "kind",
                      "count"
                    ]
                  }
                ]
              }
            },
            "additionalProperties": false,
            "required": [
              "sessionId",
              "state"
            ]
          },
          {
            "type": "null"
          }
        ]
      },
      "link": {
        "oneOf": [
          {
            "type": "object",
            "properties": {
              "kind": {
                "type": "string",
                "const": "connected"
              }
            },
            "additionalProperties": false,
            "required": [
              "kind"
            ]
          },
          {
            "type": "object",
            "properties": {
              "asOfMs": {
                "type": "integer",
                "format": "uint64",
                "minimum": 0
              },
              "kind": {
                "type": "string",
                "const": "reconnecting"
              }
            },
            "additionalProperties": false,
            "required": [
              "kind",
              "asOfMs"
            ]
          },
          {
            "type": "object",
            "properties": {
              "asOfMs": {
                "type": "integer",
                "format": "uint64",
                "minimum": 0
              },
              "kind": {
                "type": "string",
                "const": "catchingUp"
              }
            },
            "additionalProperties": false,
            "required": [
              "kind",
              "asOfMs"
            ]
          },
          {
            "type": "object",
            "properties": {
              "asOfMs": {
                "type": "integer",
                "format": "uint64",
                "minimum": 0
              },
              "kind": {
                "type": "string",
                "const": "lost"
              },
              "reason": {
                "type": "string"
              }
            },
            "additionalProperties": false,
            "required": [
              "kind",
              "reason",
              "asOfMs"
            ]
          }
        ]
      },
      "staleSessionIds": {
        "type": "array",
        "items": {
          "type": "string"
        }
      }
    },
    "additionalProperties": false,
    "required": [
      "link",
      "approval",
      "staleSessionIds"
    ]
  },
  "PluginDrivingState": {
    "description": "The screen's commands for one session, most pressing first (`R44`, `R46`, `R48`).",
    "oneOf": [
      {
        "type": "object",
        "properties": {
          "kind": {
            "type": "string",
            "const": "idle"
          }
        },
        "additionalProperties": false,
        "required": [
          "kind"
        ]
      },
      {
        "description": "Commands on their way to the Router, not yet answered.",
        "type": "object",
        "properties": {
          "count": {
            "type": "integer",
            "format": "uint32",
            "minimum": 0
          },
          "kind": {
            "type": "string",
            "const": "sending"
          }
        },
        "additionalProperties": false,
        "required": [
          "kind",
          "count"
        ]
      },
      {
        "description": "Commands whose fate is unknown: never resent by themselves, asked about by id.",
        "type": "object",
        "properties": {
          "count": {
            "type": "integer",
            "format": "uint32",
            "minimum": 0
          },
          "kind": {
            "type": "string",
            "const": "mayHaveBeenSent"
          },
          "message": {
            "type": "string"
          }
        },
        "additionalProperties": false,
        "required": [
          "kind",
          "count",
          "message"
        ]
      },
      {
        "description": "A stop sent for the running turn and not confirmed stopped.",
        "type": "object",
        "properties": {
          "kind": {
            "type": "string",
            "const": "stopping"
          },
          "message": {
            "type": "string"
          }
        },
        "additionalProperties": false,
        "required": [
          "kind",
          "message"
        ]
      },
      {
        "description": "Prompts in the session's waiting list.",
        "type": "object",
        "properties": {
          "count": {
            "type": "integer",
            "format": "uint32",
            "minimum": 0
          },
          "kind": {
            "type": "string",
            "const": "queued"
          }
        },
        "additionalProperties": false,
        "required": [
          "kind",
          "count"
        ]
      }
    ]
  },
  "PluginSessionDriving": {
    "description": "Where the screen's commands for one session stand, and the turn the Router named as\nrunning in it (`R46`, `R48`). The plugin shows the state in its status bar and counts\ninterrupt presses only against `running_turn_id`.",
    "type": "object",
    "properties": {
      "runningTurnId": {
        "description": "The Router's own id for the running turn; absent while none runs or none is named yet\n(after a reconnect, until the observation names it again).",
        "type": [
          "string",
          "null"
        ]
      },
      "sessionId": {
        "type": "string"
      },
      "state": {
        "description": "The screen's commands for one session, most pressing first (`R44`, `R46`, `R48`).",
        "oneOf": [
          {
            "type": "object",
            "properties": {
              "kind": {
                "type": "string",
                "const": "idle"
              }
            },
            "additionalProperties": false,
            "required": [
              "kind"
            ]
          },
          {
            "description": "Commands on their way to the Router, not yet answered.",
            "type": "object",
            "properties": {
              "count": {
                "type": "integer",
                "format": "uint32",
                "minimum": 0
              },
              "kind": {
                "type": "string",
                "const": "sending"
              }
            },
            "additionalProperties": false,
            "required": [
              "kind",
              "count"
            ]
          },
          {
            "description": "Commands whose fate is unknown: never resent by themselves, asked about by id.",
            "type": "object",
            "properties": {
              "count": {
                "type": "integer",
                "format": "uint32",
                "minimum": 0
              },
              "kind": {
                "type": "string",
                "const": "mayHaveBeenSent"
              },
              "message": {
                "type": "string"
              }
            },
            "additionalProperties": false,
            "required": [
              "kind",
              "count",
              "message"
            ]
          },
          {
            "description": "A stop sent for the running turn and not confirmed stopped.",
            "type": "object",
            "properties": {
              "kind": {
                "type": "string",
                "const": "stopping"
              },
              "message": {
                "type": "string"
              }
            },
            "additionalProperties": false,
            "required": [
              "kind",
              "message"
            ]
          },
          {
            "description": "Prompts in the session's waiting list.",
            "type": "object",
            "properties": {
              "count": {
                "type": "integer",
                "format": "uint32",
                "minimum": 0
              },
              "kind": {
                "type": "string",
                "const": "queued"
              }
            },
            "additionalProperties": false,
            "required": [
              "kind",
              "count"
            ]
          }
        ]
      }
    },
    "additionalProperties": false,
    "required": [
      "sessionId",
      "state"
    ]
  },
  "PluginInterruptRequest": {
    "description": "The plugin's stop for the turn it counted two presses against (`R46`): the shim refuses it\nunless that turn is still the one the Router named as running.",
    "type": "object",
    "properties": {
      "sessionId": {
        "type": "string"
      },
      "turnId": {
        "type": "string"
      }
    },
    "additionalProperties": false,
    "required": [
      "sessionId",
      "turnId"
    ]
  },
  "PluginInterruptResponse": {
    "oneOf": [
      {
        "description": "The Router has the stop on record.",
        "type": "object",
        "properties": {
          "kind": {
            "type": "string",
            "const": "stopRecorded"
          }
        },
        "additionalProperties": false,
        "required": [
          "kind"
        ]
      },
      {
        "description": "A stop for this turn is pending or its answer is unknown: no second stop was sent.",
        "type": "object",
        "properties": {
          "kind": {
            "type": "string",
            "const": "stopping"
          },
          "message": {
            "type": "string"
          }
        },
        "additionalProperties": false,
        "required": [
          "kind",
          "message"
        ]
      },
      {
        "description": "No stop was sent, or the Router refused it; the message says why.",
        "type": "object",
        "properties": {
          "kind": {
            "type": "string",
            "const": "refused"
          },
          "message": {
            "type": "string"
          }
        },
        "additionalProperties": false,
        "required": [
          "kind",
          "message"
        ]
      }
    ]
  },
  "PluginStaleEvent": {
    "type": "object",
    "properties": {
      "reason": {
        "type": "string"
      },
      "refreshNow": {
        "type": "boolean"
      },
      "sessionId": {
        "type": "string"
      }
    },
    "additionalProperties": false,
    "required": [
      "sessionId",
      "reason",
      "refreshNow"
    ]
  },
  "PluginLoadKind": {
    "type": "string",
    "enum": [
      "first",
      "older"
    ]
  },
  "PluginWitnessBeginEvent": {
    "type": "object",
    "properties": {
      "attachmentId": {
        "type": "string"
      },
      "consumerId": {
        "type": "string"
      },
      "generation": {
        "type": "integer",
        "format": "uint64",
        "minimum": 0
      },
      "groupId": {
        "type": "string"
      },
      "historyId": {
        "type": "string"
      },
      "kind": {
        "type": "string",
        "enum": [
          "first",
          "older"
        ]
      },
      "linkId": {
        "type": "string"
      },
      "machineId": {
        "type": "string"
      },
      "sessionId": {
        "type": "string"
      }
    },
    "additionalProperties": false,
    "required": [
      "groupId",
      "kind",
      "sessionId",
      "machineId",
      "consumerId",
      "linkId",
      "attachmentId",
      "historyId",
      "generation"
    ]
  },
  "PluginWitnessAckRequest": {
    "type": "object",
    "properties": {
      "accepted": {
        "type": "boolean"
      },
      "attachmentId": {
        "type": "string"
      },
      "consumerId": {
        "type": "string"
      },
      "generation": {
        "type": "integer",
        "format": "uint64",
        "minimum": 0
      },
      "groupId": {
        "type": "string"
      },
      "historyId": {
        "type": "string"
      },
      "linkId": {
        "type": "string"
      },
      "loadToken": {
        "description": "Present only when this first-page load is the one the search plugin started to open a\nhit: it claims that one-shot search-open arm (`R22`, `R37`).",
        "type": [
          "string",
          "null"
        ]
      },
      "machineId": {
        "type": "string"
      },
      "reason": {
        "type": [
          "string",
          "null"
        ]
      },
      "sessionId": {
        "type": "string"
      }
    },
    "additionalProperties": false,
    "required": [
      "groupId",
      "sessionId",
      "machineId",
      "consumerId",
      "linkId",
      "attachmentId",
      "historyId",
      "generation",
      "accepted"
    ]
  },
  "PluginWitnessAckResponse": {
    "type": "object",
    "properties": {
      "recorded": {
        "type": "boolean"
      }
    },
    "additionalProperties": false,
    "required": [
      "recorded"
    ]
  },
  "PluginWitnessCheckEvent": {
    "type": "object",
    "properties": {
      "attachmentId": {
        "type": "string"
      },
      "consumerId": {
        "type": "string"
      },
      "expectDigest": {
        "type": "string"
      },
      "generation": {
        "type": "integer",
        "format": "uint64",
        "minimum": 0
      },
      "groupId": {
        "type": [
          "string",
          "null"
        ]
      },
      "historyId": {
        "type": "string"
      },
      "linkId": {
        "type": "string"
      },
      "machineId": {
        "type": "string"
      },
      "markerNonce": {
        "type": "string"
      },
      "rangeEnd": {
        "type": "string"
      },
      "rangeStart": {
        "type": "string"
      },
      "sessionId": {
        "type": "string"
      }
    },
    "additionalProperties": false,
    "required": [
      "markerNonce",
      "sessionId",
      "machineId",
      "consumerId",
      "linkId",
      "attachmentId",
      "historyId",
      "generation",
      "rangeStart",
      "rangeEnd",
      "expectDigest"
    ]
  },
  "PluginWitnessAnswerRequest": {
    "type": "object",
    "properties": {
      "actualDigest": {
        "type": "string"
      },
      "attachmentId": {
        "type": "string"
      },
      "consumerId": {
        "type": "string"
      },
      "detail": {
        "type": [
          "string",
          "null"
        ]
      },
      "generation": {
        "type": "integer",
        "format": "uint64",
        "minimum": 0
      },
      "groupId": {
        "type": [
          "string",
          "null"
        ]
      },
      "historyId": {
        "type": "string"
      },
      "linkId": {
        "type": "string"
      },
      "machineId": {
        "type": "string"
      },
      "markerNonce": {
        "type": "string"
      },
      "matched": {
        "type": "boolean"
      },
      "rangeEnd": {
        "type": "string"
      },
      "rangeStart": {
        "type": "string"
      },
      "sessionId": {
        "type": "string"
      }
    },
    "additionalProperties": false,
    "required": [
      "markerNonce",
      "sessionId",
      "machineId",
      "consumerId",
      "linkId",
      "attachmentId",
      "historyId",
      "generation",
      "rangeStart",
      "rangeEnd",
      "matched",
      "actualDigest"
    ]
  },
  "PluginWitnessAnswerResponse": {
    "type": "object",
    "properties": {
      "accepted": {
        "type": "boolean"
      }
    },
    "additionalProperties": false,
    "required": [
      "accepted"
    ]
  },
  "PluginFocusRequest": {
    "description": "The plugin's `focus` call: the OpenCode screen now shows `session_id` (M13). The shim turns\nit into the next switch number and a `session_focus` call to the gateway.",
    "type": "object",
    "properties": {
      "sessionId": {
        "type": "string"
      }
    },
    "additionalProperties": false,
    "required": [
      "sessionId"
    ]
  },
  "PluginFocusResponse": {
    "description": "How the shim took the screen's switch.",
    "type": "object",
    "properties": {
      "staleReload": {
        "description": "True when the session was marked stale and the switch started its reload (R39).",
        "type": "boolean"
      },
      "switchNumber": {
        "description": "The shim's switch number after this call; unchanged when the session was already on\nthe screen.",
        "type": "integer",
        "format": "uint64",
        "minimum": 0
      }
    },
    "additionalProperties": false,
    "required": [
      "switchNumber",
      "staleReload"
    ]
  },
  "DecimalPosition": {
    "type": "string",
    "maxLength": 20,
    "minLength": 1,
    "pattern": "^(0|[1-9][0-9]*)$"
  },
  "SessionPosition": {
    "description": "A reader's exact place in a session (adopted `SessionPosition`): in a saved history that\noutlives a Router restart, or in one in-memory run that does not.",
    "oneOf": [
      {
        "type": "object",
        "properties": {
          "event": {
            "type": "string",
            "maxLength": 20,
            "minLength": 1,
            "pattern": "^(0|[1-9][0-9]*)$"
          },
          "historyId": {
            "type": "string"
          },
          "kind": {
            "type": "string",
            "const": "savedHistory"
          }
        },
        "additionalProperties": false,
        "required": [
          "kind",
          "historyId",
          "event"
        ]
      },
      {
        "type": "object",
        "properties": {
          "event": {
            "type": "string",
            "maxLength": 20,
            "minLength": 1,
            "pattern": "^(0|[1-9][0-9]*)$"
          },
          "kind": {
            "type": "string",
            "const": "inMemoryRun"
          },
          "routerRunId": {
            "type": "string"
          }
        },
        "additionalProperties": false,
        "required": [
          "kind",
          "routerRunId",
          "event"
        ]
      }
    ]
  },
  "SearchHitRef": {
    "description": "One item a search returned (adopted `SearchHitRef`): its history, stable id, fixed place,\nand the saved event whose body matched.",
    "type": "object",
    "properties": {
      "historyId": {
        "type": "string"
      },
      "itemId": {
        "type": "string"
      },
      "place": {
        "type": "string",
        "maxLength": 20,
        "minLength": 1,
        "pattern": "^(0|[1-9][0-9]*)$"
      },
      "revision": {
        "type": "string",
        "maxLength": 20,
        "minLength": 1,
        "pattern": "^(0|[1-9][0-9]*)$"
      }
    },
    "additionalProperties": false,
    "required": [
      "historyId",
      "itemId",
      "place",
      "revision"
    ]
  },
  "SearchMatchedField": {
    "description": "Which searched field of the item matched. A tool's output is never searched.",
    "type": "string",
    "enum": [
      "userMessage",
      "assistantText",
      "toolRequest"
    ]
  },
  "HitMatch": {
    "description": "For a page around a search hit: whether the hit's item changed since the search.",
    "type": "string",
    "enum": [
      "unchanged",
      "changed"
    ]
  },
  "PluginSearchRequest": {
    "description": "One search as the user typed it. Each new query carries a larger `generation`; the shim\ncancels the older search and answers it as superseded.",
    "type": "object",
    "properties": {
      "generation": {
        "type": "integer",
        "format": "uint64",
        "minimum": 0
      },
      "sessionId": {
        "type": "string"
      },
      "words": {
        "type": "string"
      }
    },
    "additionalProperties": false,
    "required": [
      "sessionId",
      "generation",
      "words"
    ]
  },
  "PluginSearchHit": {
    "type": "object",
    "properties": {
      "cut": {
        "anyOf": [
          {
            "description": "A reader's exact place in a session (adopted `SessionPosition`): in a saved history that\noutlives a Router restart, or in one in-memory run that does not.",
            "oneOf": [
              {
                "type": "object",
                "properties": {
                  "event": {
                    "type": "string",
                    "maxLength": 20,
                    "minLength": 1,
                    "pattern": "^(0|[1-9][0-9]*)$"
                  },
                  "historyId": {
                    "type": "string"
                  },
                  "kind": {
                    "type": "string",
                    "const": "savedHistory"
                  }
                },
                "additionalProperties": false,
                "required": [
                  "kind",
                  "historyId",
                  "event"
                ]
              },
              {
                "type": "object",
                "properties": {
                  "event": {
                    "type": "string",
                    "maxLength": 20,
                    "minLength": 1,
                    "pattern": "^(0|[1-9][0-9]*)$"
                  },
                  "kind": {
                    "type": "string",
                    "const": "inMemoryRun"
                  },
                  "routerRunId": {
                    "type": "string"
                  }
                },
                "additionalProperties": false,
                "required": [
                  "kind",
                  "routerRunId",
                  "event"
                ]
              }
            ]
          },
          {
            "type": "null"
          }
        ]
      },
      "depthAtCut": {
        "description": "How deep the hit's message sat at `cut`; 1 is the newest. Absent when the source\nmeasured no depth (a Router search over the link).",
        "type": [
          "integer",
          "null"
        ],
        "format": "uint32",
        "minimum": 0
      },
      "hit": {
        "description": "One item a search returned (adopted `SearchHitRef`): its history, stable id, fixed place,\nand the saved event whose body matched.",
        "type": "object",
        "properties": {
          "historyId": {
            "type": "string"
          },
          "itemId": {
            "type": "string"
          },
          "place": {
            "type": "string",
            "maxLength": 20,
            "minLength": 1,
            "pattern": "^(0|[1-9][0-9]*)$"
          },
          "revision": {
            "type": "string",
            "maxLength": 20,
            "minLength": 1,
            "pattern": "^(0|[1-9][0-9]*)$"
          }
        },
        "additionalProperties": false,
        "required": [
          "historyId",
          "itemId",
          "place",
          "revision"
        ]
      },
      "matchedField": {
        "description": "Which searched field of the item matched. A tool's output is never searched.",
        "type": "string",
        "enum": [
          "userMessage",
          "assistantText",
          "toolRequest"
        ]
      },
      "sessionId": {
        "description": "The session the hit belongs to, which may differ from the session the search was\nasked from (a search over the link spans every readable session); its context and its\nopen are asked for in this session.",
        "type": "string"
      },
      "snippet": {
        "description": "Empty when the source sent no snippet for this hit.",
        "type": "string"
      }
    },
    "additionalProperties": false,
    "required": [
      "sessionId",
      "hit",
      "matchedField",
      "snippet"
    ]
  },
  "PluginSearchOutcome": {
    "oneOf": [
      {
        "type": "object",
        "properties": {
          "hits": {
            "type": "array",
            "items": {
              "type": "object",
              "properties": {
                "cut": {
                  "anyOf": [
                    {
                      "description": "A reader's exact place in a session (adopted `SessionPosition`): in a saved history that\noutlives a Router restart, or in one in-memory run that does not.",
                      "oneOf": [
                        {
                          "type": "object",
                          "properties": {
                            "event": {
                              "type": "string",
                              "maxLength": 20,
                              "minLength": 1,
                              "pattern": "^(0|[1-9][0-9]*)$"
                            },
                            "historyId": {
                              "type": "string"
                            },
                            "kind": {
                              "type": "string",
                              "const": "savedHistory"
                            }
                          },
                          "additionalProperties": false,
                          "required": [
                            "kind",
                            "historyId",
                            "event"
                          ]
                        },
                        {
                          "type": "object",
                          "properties": {
                            "event": {
                              "type": "string",
                              "maxLength": 20,
                              "minLength": 1,
                              "pattern": "^(0|[1-9][0-9]*)$"
                            },
                            "kind": {
                              "type": "string",
                              "const": "inMemoryRun"
                            },
                            "routerRunId": {
                              "type": "string"
                            }
                          },
                          "additionalProperties": false,
                          "required": [
                            "kind",
                            "routerRunId",
                            "event"
                          ]
                        }
                      ]
                    },
                    {
                      "type": "null"
                    }
                  ]
                },
                "depthAtCut": {
                  "description": "How deep the hit's message sat at `cut`; 1 is the newest. Absent when the source\nmeasured no depth (a Router search over the link).",
                  "type": [
                    "integer",
                    "null"
                  ],
                  "format": "uint32",
                  "minimum": 0
                },
                "hit": {
                  "description": "One item a search returned (adopted `SearchHitRef`): its history, stable id, fixed place,\nand the saved event whose body matched.",
                  "type": "object",
                  "properties": {
                    "historyId": {
                      "type": "string"
                    },
                    "itemId": {
                      "type": "string"
                    },
                    "place": {
                      "type": "string",
                      "maxLength": 20,
                      "minLength": 1,
                      "pattern": "^(0|[1-9][0-9]*)$"
                    },
                    "revision": {
                      "type": "string",
                      "maxLength": 20,
                      "minLength": 1,
                      "pattern": "^(0|[1-9][0-9]*)$"
                    }
                  },
                  "additionalProperties": false,
                  "required": [
                    "historyId",
                    "itemId",
                    "place",
                    "revision"
                  ]
                },
                "matchedField": {
                  "description": "Which searched field of the item matched. A tool's output is never searched.",
                  "type": "string",
                  "enum": [
                    "userMessage",
                    "assistantText",
                    "toolRequest"
                  ]
                },
                "sessionId": {
                  "description": "The session the hit belongs to, which may differ from the session the search was\nasked from (a search over the link spans every readable session); its context and its\nopen are asked for in this session.",
                  "type": "string"
                },
                "snippet": {
                  "description": "Empty when the source sent no snippet for this hit.",
                  "type": "string"
                }
              },
              "additionalProperties": false,
              "required": [
                "sessionId",
                "hit",
                "matchedField",
                "snippet"
              ]
            }
          },
          "kind": {
            "type": "string",
            "const": "hits"
          },
          "truncated": {
            "type": "boolean"
          }
        },
        "additionalProperties": false,
        "required": [
          "kind",
          "hits",
          "truncated"
        ]
      },
      {
        "description": "A newer search replaced this one; its results are never shown.",
        "type": "object",
        "properties": {
          "kind": {
            "type": "string",
            "const": "superseded"
          }
        },
        "additionalProperties": false,
        "required": [
          "kind"
        ]
      },
      {
        "type": "object",
        "properties": {
          "kind": {
            "type": "string",
            "const": "failed"
          },
          "reason": {
            "type": "string"
          }
        },
        "additionalProperties": false,
        "required": [
          "kind",
          "reason"
        ]
      }
    ]
  },
  "PluginSearchResponse": {
    "type": "object",
    "properties": {
      "generation": {
        "type": "integer",
        "format": "uint64",
        "minimum": 0
      },
      "outcome": {
        "oneOf": [
          {
            "type": "object",
            "properties": {
              "hits": {
                "type": "array",
                "items": {
                  "type": "object",
                  "properties": {
                    "cut": {
                      "anyOf": [
                        {
                          "description": "A reader's exact place in a session (adopted `SessionPosition`): in a saved history that\noutlives a Router restart, or in one in-memory run that does not.",
                          "oneOf": [
                            {
                              "type": "object",
                              "properties": {
                                "event": {
                                  "type": "string",
                                  "maxLength": 20,
                                  "minLength": 1,
                                  "pattern": "^(0|[1-9][0-9]*)$"
                                },
                                "historyId": {
                                  "type": "string"
                                },
                                "kind": {
                                  "type": "string",
                                  "const": "savedHistory"
                                }
                              },
                              "additionalProperties": false,
                              "required": [
                                "kind",
                                "historyId",
                                "event"
                              ]
                            },
                            {
                              "type": "object",
                              "properties": {
                                "event": {
                                  "type": "string",
                                  "maxLength": 20,
                                  "minLength": 1,
                                  "pattern": "^(0|[1-9][0-9]*)$"
                                },
                                "kind": {
                                  "type": "string",
                                  "const": "inMemoryRun"
                                },
                                "routerRunId": {
                                  "type": "string"
                                }
                              },
                              "additionalProperties": false,
                              "required": [
                                "kind",
                                "routerRunId",
                                "event"
                              ]
                            }
                          ]
                        },
                        {
                          "type": "null"
                        }
                      ]
                    },
                    "depthAtCut": {
                      "description": "How deep the hit's message sat at `cut`; 1 is the newest. Absent when the source\nmeasured no depth (a Router search over the link).",
                      "type": [
                        "integer",
                        "null"
                      ],
                      "format": "uint32",
                      "minimum": 0
                    },
                    "hit": {
                      "description": "One item a search returned (adopted `SearchHitRef`): its history, stable id, fixed place,\nand the saved event whose body matched.",
                      "type": "object",
                      "properties": {
                        "historyId": {
                          "type": "string"
                        },
                        "itemId": {
                          "type": "string"
                        },
                        "place": {
                          "type": "string",
                          "maxLength": 20,
                          "minLength": 1,
                          "pattern": "^(0|[1-9][0-9]*)$"
                        },
                        "revision": {
                          "type": "string",
                          "maxLength": 20,
                          "minLength": 1,
                          "pattern": "^(0|[1-9][0-9]*)$"
                        }
                      },
                      "additionalProperties": false,
                      "required": [
                        "historyId",
                        "itemId",
                        "place",
                        "revision"
                      ]
                    },
                    "matchedField": {
                      "description": "Which searched field of the item matched. A tool's output is never searched.",
                      "type": "string",
                      "enum": [
                        "userMessage",
                        "assistantText",
                        "toolRequest"
                      ]
                    },
                    "sessionId": {
                      "description": "The session the hit belongs to, which may differ from the session the search was\nasked from (a search over the link spans every readable session); its context and its\nopen are asked for in this session.",
                      "type": "string"
                    },
                    "snippet": {
                      "description": "Empty when the source sent no snippet for this hit.",
                      "type": "string"
                    }
                  },
                  "additionalProperties": false,
                  "required": [
                    "sessionId",
                    "hit",
                    "matchedField",
                    "snippet"
                  ]
                }
              },
              "kind": {
                "type": "string",
                "const": "hits"
              },
              "truncated": {
                "type": "boolean"
              }
            },
            "additionalProperties": false,
            "required": [
              "kind",
              "hits",
              "truncated"
            ]
          },
          {
            "description": "A newer search replaced this one; its results are never shown.",
            "type": "object",
            "properties": {
              "kind": {
                "type": "string",
                "const": "superseded"
              }
            },
            "additionalProperties": false,
            "required": [
              "kind"
            ]
          },
          {
            "type": "object",
            "properties": {
              "kind": {
                "type": "string",
                "const": "failed"
              },
              "reason": {
                "type": "string"
              }
            },
            "additionalProperties": false,
            "required": [
              "kind",
              "reason"
            ]
          }
        ]
      }
    },
    "additionalProperties": false,
    "required": [
      "generation",
      "outcome"
    ]
  },
  "PluginHitContextRequest": {
    "description": "Read the whole messages around one hit for the plugin's own page.",
    "type": "object",
    "properties": {
      "hit": {
        "description": "One item a search returned (adopted `SearchHitRef`): its history, stable id, fixed place,\nand the saved event whose body matched.",
        "type": "object",
        "properties": {
          "historyId": {
            "type": "string"
          },
          "itemId": {
            "type": "string"
          },
          "place": {
            "type": "string",
            "maxLength": 20,
            "minLength": 1,
            "pattern": "^(0|[1-9][0-9]*)$"
          },
          "revision": {
            "type": "string",
            "maxLength": 20,
            "minLength": 1,
            "pattern": "^(0|[1-9][0-9]*)$"
          }
        },
        "additionalProperties": false,
        "required": [
          "historyId",
          "itemId",
          "place",
          "revision"
        ]
      },
      "sessionId": {
        "type": "string"
      }
    },
    "additionalProperties": false,
    "required": [
      "sessionId",
      "hit"
    ]
  },
  "PluginContextRole": {
    "type": "string",
    "enum": [
      "user",
      "assistant",
      "notice"
    ]
  },
  "PluginContextRow": {
    "type": "object",
    "properties": {
      "isHit": {
        "type": "boolean"
      },
      "messageId": {
        "type": "string"
      },
      "role": {
        "type": "string",
        "enum": [
          "user",
          "assistant",
          "notice"
        ]
      },
      "text": {
        "type": "string"
      }
    },
    "additionalProperties": false,
    "required": [
      "messageId",
      "role",
      "text",
      "isHit"
    ]
  },
  "PluginHitContextOutcome": {
    "oneOf": [
      {
        "type": "object",
        "properties": {
          "hit": {
            "description": "For a page around a search hit: whether the hit's item changed since the search.",
            "type": "string",
            "enum": [
              "unchanged",
              "changed"
            ]
          },
          "kind": {
            "type": "string",
            "const": "context"
          },
          "rows": {
            "type": "array",
            "items": {
              "type": "object",
              "properties": {
                "isHit": {
                  "type": "boolean"
                },
                "messageId": {
                  "type": "string"
                },
                "role": {
                  "type": "string",
                  "enum": [
                    "user",
                    "assistant",
                    "notice"
                  ]
                },
                "text": {
                  "type": "string"
                }
              },
              "additionalProperties": false,
              "required": [
                "messageId",
                "role",
                "text",
                "isHit"
              ]
            }
          }
        },
        "additionalProperties": false,
        "required": [
          "kind",
          "rows",
          "hit"
        ]
      },
      {
        "description": "The hit's item was removed, or its history replaced, since the search.",
        "type": "object",
        "properties": {
          "kind": {
            "type": "string",
            "const": "expired"
          }
        },
        "additionalProperties": false,
        "required": [
          "kind"
        ]
      },
      {
        "type": "object",
        "properties": {
          "kind": {
            "type": "string",
            "const": "failed"
          },
          "reason": {
            "type": "string"
          }
        },
        "additionalProperties": false,
        "required": [
          "kind",
          "reason"
        ]
      }
    ]
  },
  "PluginHitContextResponse": {
    "type": "object",
    "properties": {
      "outcome": {
        "oneOf": [
          {
            "type": "object",
            "properties": {
              "hit": {
                "description": "For a page around a search hit: whether the hit's item changed since the search.",
                "type": "string",
                "enum": [
                  "unchanged",
                  "changed"
                ]
              },
              "kind": {
                "type": "string",
                "const": "context"
              },
              "rows": {
                "type": "array",
                "items": {
                  "type": "object",
                  "properties": {
                    "isHit": {
                      "type": "boolean"
                    },
                    "messageId": {
                      "type": "string"
                    },
                    "role": {
                      "type": "string",
                      "enum": [
                        "user",
                        "assistant",
                        "notice"
                      ]
                    },
                    "text": {
                      "type": "string"
                    }
                  },
                  "additionalProperties": false,
                  "required": [
                    "messageId",
                    "role",
                    "text",
                    "isHit"
                  ]
                }
              }
            },
            "additionalProperties": false,
            "required": [
              "kind",
              "rows",
              "hit"
            ]
          },
          {
            "description": "The hit's item was removed, or its history replaced, since the search.",
            "type": "object",
            "properties": {
              "kind": {
                "type": "string",
                "const": "expired"
              }
            },
            "additionalProperties": false,
            "required": [
              "kind"
            ]
          },
          {
            "type": "object",
            "properties": {
              "kind": {
                "type": "string",
                "const": "failed"
              },
              "reason": {
                "type": "string"
              }
            },
            "additionalProperties": false,
            "required": [
              "kind",
              "reason"
            ]
          }
        ]
      }
    },
    "additionalProperties": false,
    "required": [
      "outcome"
    ]
  },
  "PluginOpenHitRequest": {
    "description": "Ask to open a hit in the transcript. Only hits at most 600 messages deep may be opened\n(`A16`); the shim arms one bounded first response for one native load. A hit whose depth\nthe search measured is refused up front past the limit; one without a measured depth is\narmed, and the Gateway's newest-through-hit read decides its depth at the fresh cut.",
    "type": "object",
    "properties": {
      "depthAtCut": {
        "type": [
          "integer",
          "null"
        ],
        "format": "uint32",
        "minimum": 0
      },
      "hit": {
        "description": "One item a search returned (adopted `SearchHitRef`): its history, stable id, fixed place,\nand the saved event whose body matched.",
        "type": "object",
        "properties": {
          "historyId": {
            "type": "string"
          },
          "itemId": {
            "type": "string"
          },
          "place": {
            "type": "string",
            "maxLength": 20,
            "minLength": 1,
            "pattern": "^(0|[1-9][0-9]*)$"
          },
          "revision": {
            "type": "string",
            "maxLength": 20,
            "minLength": 1,
            "pattern": "^(0|[1-9][0-9]*)$"
          }
        },
        "additionalProperties": false,
        "required": [
          "historyId",
          "itemId",
          "place",
          "revision"
        ]
      },
      "sessionId": {
        "type": "string"
      },
      "witnessedCutN": {
        "description": "The cut the depth was measured at.",
        "anyOf": [
          {
            "type": "string",
            "maxLength": 20,
            "minLength": 1,
            "pattern": "^(0|[1-9][0-9]*)$"
          },
          {
            "type": "null"
          }
        ]
      }
    },
    "additionalProperties": false,
    "required": [
      "sessionId",
      "hit"
    ]
  },
  "PluginOpenHitOutcome": {
    "oneOf": [
      {
        "description": "One first-page load acknowledged with `load_token` receives the bounded first response.",
        "type": "object",
        "properties": {
          "kind": {
            "type": "string",
            "const": "armed"
          },
          "loadToken": {
            "type": "string"
          },
          "messageId": {
            "type": "string"
          }
        },
        "additionalProperties": false,
        "required": [
          "kind",
          "loadToken",
          "messageId"
        ]
      },
      {
        "type": "object",
        "properties": {
          "depth": {
            "type": "integer",
            "format": "uint32",
            "minimum": 0
          },
          "kind": {
            "type": "string",
            "const": "tooDeep"
          },
          "limit": {
            "type": "integer",
            "format": "uint32",
            "minimum": 0
          }
        },
        "additionalProperties": false,
        "required": [
          "kind",
          "depth",
          "limit"
        ]
      },
      {
        "type": "object",
        "properties": {
          "kind": {
            "type": "string",
            "const": "refused"
          },
          "reason": {
            "type": "string"
          }
        },
        "additionalProperties": false,
        "required": [
          "kind",
          "reason"
        ]
      }
    ]
  },
  "PluginOpenHitResponse": {
    "type": "object",
    "properties": {
      "outcome": {
        "oneOf": [
          {
            "description": "One first-page load acknowledged with `load_token` receives the bounded first response.",
            "type": "object",
            "properties": {
              "kind": {
                "type": "string",
                "const": "armed"
              },
              "loadToken": {
                "type": "string"
              },
              "messageId": {
                "type": "string"
              }
            },
            "additionalProperties": false,
            "required": [
              "kind",
              "loadToken",
              "messageId"
            ]
          },
          {
            "type": "object",
            "properties": {
              "depth": {
                "type": "integer",
                "format": "uint32",
                "minimum": 0
              },
              "kind": {
                "type": "string",
                "const": "tooDeep"
              },
              "limit": {
                "type": "integer",
                "format": "uint32",
                "minimum": 0
              }
            },
            "additionalProperties": false,
            "required": [
              "kind",
              "depth",
              "limit"
            ]
          },
          {
            "type": "object",
            "properties": {
              "kind": {
                "type": "string",
                "const": "refused"
              },
              "reason": {
                "type": "string"
              }
            },
            "additionalProperties": false,
            "required": [
              "kind",
              "reason"
            ]
          }
        ]
      }
    },
    "additionalProperties": false,
    "required": [
      "outcome"
    ]
  },
  "PluginSearchOpenEvent": {
    "description": "How a claimed search-open load ended, sent to the plugin as an event.",
    "oneOf": [
      {
        "description": "The bounded first response holds every message down to the hit.",
        "type": "object",
        "properties": {
          "hitDepth": {
            "type": "integer",
            "format": "uint32",
            "minimum": 0
          },
          "kind": {
            "type": "string",
            "const": "opened"
          },
          "loadToken": {
            "type": "string"
          },
          "messageId": {
            "type": "string"
          },
          "sessionId": {
            "type": "string"
          }
        },
        "additionalProperties": false,
        "required": [
          "kind",
          "sessionId",
          "loadToken",
          "messageId",
          "hitDepth"
        ]
      },
      {
        "description": "The hit moved deeper than the limit at the fresh cut; an ordinary page was served.",
        "type": "object",
        "properties": {
          "kind": {
            "type": "string",
            "const": "declinedTooDeep"
          },
          "limit": {
            "type": "integer",
            "format": "uint32",
            "minimum": 0
          },
          "loadToken": {
            "type": "string"
          },
          "sessionId": {
            "type": "string"
          }
        },
        "additionalProperties": false,
        "required": [
          "kind",
          "sessionId",
          "loadToken",
          "limit"
        ]
      },
      {
        "description": "The arm retired without opening (aborted load, expired arm or failed read).",
        "type": "object",
        "properties": {
          "kind": {
            "type": "string",
            "const": "retired"
          },
          "loadToken": {
            "type": "string"
          },
          "reason": {
            "type": "string"
          },
          "sessionId": {
            "type": "string"
          }
        },
        "additionalProperties": false,
        "required": [
          "kind",
          "sessionId",
          "loadToken",
          "reason"
        ]
      }
    ]
  }
} as const;

export const SWITCHBOARD_PLUGIN_RPC_ID = "switchboard.stage1" as const;

export const switchboardPluginRpcContract = {
  id: SWITCHBOARD_PLUGIN_RPC_ID,
  methods: {
    status: {
      input: pluginWireSchemas.PluginStatusRequest,
      output: pluginWireSchemas.PluginStatusResponse,
    },
    witnessAck: {
      input: pluginWireSchemas.PluginWitnessAckRequest,
      output: pluginWireSchemas.PluginWitnessAckResponse,
    },
    witnessAnswer: {
      input: pluginWireSchemas.PluginWitnessAnswerRequest,
      output: pluginWireSchemas.PluginWitnessAnswerResponse,
    },
    focus: {
      input: pluginWireSchemas.PluginFocusRequest,
      output: pluginWireSchemas.PluginFocusResponse,
    },
    interrupt: {
      input: pluginWireSchemas.PluginInterruptRequest,
      output: pluginWireSchemas.PluginInterruptResponse,
    },
    search: {
      input: pluginWireSchemas.PluginSearchRequest,
      output: pluginWireSchemas.PluginSearchResponse,
    },
    hitContext: {
      input: pluginWireSchemas.PluginHitContextRequest,
      output: pluginWireSchemas.PluginHitContextResponse,
    },
    openHit: {
      input: pluginWireSchemas.PluginOpenHitRequest,
      output: pluginWireSchemas.PluginOpenHitResponse,
    },
  },
  events: {
    statusChanged: { schema: pluginWireSchemas.PluginStatusResponse },
    stale: { schema: pluginWireSchemas.PluginStaleEvent },
    witnessBegin: { schema: pluginWireSchemas.PluginWitnessBeginEvent },
    witnessCheck: { schema: pluginWireSchemas.PluginWitnessCheckEvent },
    searchOpen: { schema: pluginWireSchemas.PluginSearchOpenEvent },
  },
} as const;
