// Generated from crates/agentstudio-gateway-contract/contract/local-frames.json by generate-contract.ts.
// Effect-free portable contract for OpenCode TUI plugins (R25). Do not edit by hand.

export type PluginLinkState = ({ readonly "kind": "connected" } | { readonly "asOfMs": number; readonly "kind": "reconnecting" } | { readonly "asOfMs": number; readonly "kind": "catchingUp" } | { readonly "asOfMs": number; readonly "kind": "lost"; readonly "reason": string });
export type PluginApprovalState = ({ readonly "kind": "none" } | { readonly "kind": "unavailable"; readonly "reason": string } | { readonly "count": number; readonly "kind": "waitingApproval"; readonly "message": string } | { readonly "count": number; readonly "kind": "waitingQuestion"; readonly "message": string });
export type PluginStatusRequest = { readonly "sessionId": string };
export type PluginStatusResponse = { readonly "approval": PluginApprovalState; readonly "link": PluginLinkState; readonly "staleSessionIds": readonly (string)[] };
export type PluginStaleEvent = { readonly "reason": string; readonly "refreshNow": boolean; readonly "sessionId": string };
export type PluginLoadKind = ("first" | "older");
export type PluginWitnessBeginEvent = { readonly "attachmentId": string; readonly "consumerId": string; readonly "generation": number; readonly "groupId": string; readonly "historyId": string; readonly "kind": PluginLoadKind; readonly "linkId": string; readonly "machineId": string; readonly "sessionId": string };
export type PluginWitnessAckRequest = { readonly "accepted": boolean; readonly "attachmentId": string; readonly "consumerId": string; readonly "generation": number; readonly "groupId": string; readonly "historyId": string; readonly "linkId": string; readonly "machineId": string; readonly "reason"?: (string | null); readonly "sessionId": string };
export type PluginWitnessAckResponse = { readonly "recorded": boolean };
export type PluginWitnessCheckEvent = { readonly "attachmentId": string; readonly "consumerId": string; readonly "expectDigest": string; readonly "generation": number; readonly "groupId"?: (string | null); readonly "historyId": string; readonly "linkId": string; readonly "machineId": string; readonly "markerNonce": string; readonly "rangeEnd": string; readonly "rangeStart": string; readonly "sessionId": string };
export type PluginWitnessAnswerRequest = { readonly "actualDigest": string; readonly "attachmentId": string; readonly "consumerId": string; readonly "detail"?: (string | null); readonly "generation": number; readonly "groupId"?: (string | null); readonly "historyId": string; readonly "linkId": string; readonly "machineId": string; readonly "markerNonce": string; readonly "matched": boolean; readonly "rangeEnd": string; readonly "rangeStart": string; readonly "sessionId": string };
export type PluginWitnessAnswerResponse = { readonly "accepted": boolean };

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
  },
  events: {
    statusChanged: { schema: pluginWireSchemas.PluginStatusResponse },
    stale: { schema: pluginWireSchemas.PluginStaleEvent },
    witnessBegin: { schema: pluginWireSchemas.PluginWitnessBeginEvent },
    witnessCheck: { schema: pluginWireSchemas.PluginWitnessCheckEvent },
  },
} as const;
