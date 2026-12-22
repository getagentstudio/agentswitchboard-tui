use agentstudio_gateway_contract::{
    session_command_wire::SessionCommandArguments, session_contract::SessionRef,
};
use serde_json::{Map, Value};

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum CommandValidationError {
    #[error("command request must contain a non-empty string requestId")]
    MissingRequestId,
    #[error(
        "interrupt request must contain action.kind == \"interruptTurn\" and a non-empty string action.targetTurnId"
    )]
    InvalidInterruptAction,
}

/// The command ID comes from the immutable wire request.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ValidatedCommandRequest {
    command_id: String,
    request: Map<String, Value>,
}

impl ValidatedCommandRequest {
    pub fn parse(request: Map<String, Value>) -> Result<Self, CommandValidationError> {
        let command_id = request
            .get("requestId")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .ok_or(CommandValidationError::MissingRequestId)?
            .to_owned();
        Ok(Self {
            command_id,
            request,
        })
    }
    pub fn command_id(&self) -> &str {
        &self.command_id
    }
    pub fn action_kind(&self) -> Option<&str> {
        self.request.get("action")?.get("kind")?.as_str()
    }
    pub fn into_arguments(self, target: SessionRef) -> SessionCommandArguments {
        SessionCommandArguments {
            target,
            request: self.request,
        }
    }
}

/// The interrupt guard and the gateway use the same turn identity.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ValidatedInterruptRequest {
    command: ValidatedCommandRequest,
    turn_id: String,
}
impl ValidatedInterruptRequest {
    pub fn parse(request: Map<String, Value>) -> Result<Self, CommandValidationError> {
        let command = ValidatedCommandRequest::parse(request)?;
        let turn_id = command
            .request
            .get("action")
            .filter(|action| action.get("kind").and_then(Value::as_str) == Some("interruptTurn"))
            .and_then(|action| action.get("targetTurnId"))
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .ok_or(CommandValidationError::InvalidInterruptAction)?
            .to_owned();
        Ok(Self { command, turn_id })
    }
    pub fn command_id(&self) -> &str {
        self.command.command_id()
    }
    pub fn turn_id(&self) -> &str {
        &self.turn_id
    }
    pub fn into_arguments(self, target: SessionRef) -> SessionCommandArguments {
        self.command.into_arguments(target)
    }
}
