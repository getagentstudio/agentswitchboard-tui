//! Keep absent measurements absent until the required OpenCode numeric edge (R64).
use adapter_api::generated::TokenUsageInfo;
use agstui_projection::{ProjectedItem, SessionProjection};
use std::collections::BTreeMap;
use switchboard_session_payloads::{UsageAmount, UsageMetric, UsageReading, UsageScope};

#[derive(Default, Clone, PartialEq)]
pub(crate) struct Measurements {
    input: Option<f64>,
    output: Option<f64>,
    reasoning: Option<f64>,
    read: Option<f64>,
    write: Option<f64>,
    pub cost: Option<f64>,
    context: Option<(u64, Option<u64>)>,
}

impl Measurements {
    fn record(&mut self, reading: &UsageReading) {
        match (&reading.metric, &reading.amount) {
            (UsageMetric::Cost, UsageAmount::Money { amount, currency })
                if currency.as_str().eq_ignore_ascii_case("USD") =>
            {
                self.cost = amount
                    .as_str()
                    .parse::<f64>()
                    .ok()
                    .filter(|n| n.is_finite());
            }
            (UsageMetric::ContextUsed, UsageAmount::Count { value, capacity }) => {
                self.context = Some((
                    value.get(),
                    capacity.as_ref().map(|n| n.get()).filter(|n| *n > 0),
                ));
            }
            (metric, UsageAmount::Count { value, .. }) => {
                let field = match metric {
                    UsageMetric::InputTokens => &mut self.input,
                    UsageMetric::OutputTokens => &mut self.output,
                    UsageMetric::ReasoningTokens => &mut self.reasoning,
                    UsageMetric::CacheReadTokens => &mut self.read,
                    UsageMetric::CacheWriteTokens => &mut self.write,
                    _ => return,
                };
                *field = serde_json::Number::from(value.get()).as_f64();
            }
            _ => {}
        }
    }

    pub fn tokens(&self) -> Option<TokenUsageInfo> {
        // OpenCode sums categories for context. Carry a provider's single
        // context count in input only when there is no breakdown to sum.
        if [
            self.input,
            self.output,
            self.reasoning,
            self.read,
            self.write,
        ]
        .iter()
        .all(Option::is_none)
        {
            let (used, _) = self.context.filter(|(used, _)| *used > 0)?;
            return Some(TokenUsageInfo {
                input: serde_json::Number::from(used).as_f64()?,
                ..Default::default()
            });
        }
        let mut tokens = TokenUsageInfo::default();
        if let Some(value) = self.input {
            tokens.input = value;
        }
        if let Some(value) = self.output {
            tokens.output = value;
        }
        if let Some(value) = self.reasoning {
            tokens.reasoning = value;
        }
        if let Some(value) = self.read {
            tokens.cache.read = value;
        }
        if let Some(value) = self.write {
            tokens.cache.write = value;
        }
        let total = tokens.input
            + tokens.output
            + tokens.reasoning
            + tokens.cache.read
            + tokens.cache.write;
        (total > 0.0 && total.is_finite()).then_some(tokens)
    }

    pub fn write_session(&self, row: &mut serde_json::Value) {
        if let Some(fields) = row.as_object_mut() {
            fields.insert(
                "tokens".into(),
                serde_json::json!(self.tokens().unwrap_or_default()),
            );
            fields.insert("cost".into(), self.cost.unwrap_or_default().into());
        }
    }
}

#[derive(Default)]
pub(crate) struct UsageWindow {
    pub totals: Measurements,
    turns: BTreeMap<String, Measurements>,
    owners: BTreeMap<String, String>,
    latest_assistant: Option<String>,
    pub latest_context: Option<(Option<String>, u64)>,
}

impl UsageWindow {
    pub fn read(projection: &SessionProjection) -> Self {
        let mut window = Self::default();
        if projection.revoked() {
            return window;
        }
        for message in projection.messages() {
            for item in &message.items {
                if let ProjectedItem::Usage {
                    turn_id, readings, ..
                } = item
                {
                    for reading in readings {
                        match reading.scope {
                            UsageScope::Session => window.totals.record(reading),
                            UsageScope::Turn => {
                                if let Some(turn) = turn_id {
                                    window
                                        .turns
                                        .entry(turn.clone())
                                        .or_default()
                                        .record(reading);
                                }
                            }
                        }
                        if matches!(reading.metric, UsageMetric::ContextUsed) {
                            window.latest_context = match &reading.amount {
                                UsageAmount::Count {
                                    capacity: Some(cap),
                                    ..
                                } if cap.get() > 0 => Some((turn_id.clone(), cap.get())),
                                _ => None,
                            };
                        }
                    }
                }
            }
            if message.items.iter().any(|item| {
                matches!(
                    item,
                    ProjectedItem::AssistantMessage { .. }
                        | ProjectedItem::AssistantThinking { .. }
                        | ProjectedItem::ToolCall(_)
                        | ProjectedItem::Plan { .. }
                )
            }) {
                window.latest_assistant = Some(message.stable_id.clone());
                if let Some(turn) = &message.turn_id {
                    window
                        .owners
                        .insert(turn.clone(), message.stable_id.clone());
                }
            }
        }
        window.aggregate();
        window
    }
    fn aggregate(&mut self) {
        // Snapshots replace prior readings for that scope. Never add a session total to its turns.
        let sum = |field: fn(&Measurements) -> Option<f64>| {
            self.turns
                .values()
                .filter_map(field)
                .reduce(|a, b| a + b)
                .filter(|v| v.is_finite())
        };
        self.totals.input = self.totals.input.or_else(|| sum(|m| m.input));
        self.totals.output = self.totals.output.or_else(|| sum(|m| m.output));
        self.totals.reasoning = self.totals.reasoning.or_else(|| sum(|m| m.reasoning));
        self.totals.read = self.totals.read.or_else(|| sum(|m| m.read));
        self.totals.write = self.totals.write.or_else(|| sum(|m| m.write));
        self.totals.cost = self.totals.cost.or_else(|| sum(|m| m.cost));
    }
    pub fn answer(&self, message: &agstui_projection::ProjectedMessage) -> Option<&Measurements> {
        let reported = |m: &Measurements| m.tokens().is_some() || m.cost.is_some();
        if let Some(turn) = &message.turn_id
            && self.owners.get(turn) == Some(&message.stable_id)
            && let Some(measured) = self.turns.get(turn)
            && reported(measured)
        {
            return Some(measured);
        }
        (self.latest_assistant.as_ref() == Some(&message.stable_id) && reported(&self.totals))
            .then_some(&self.totals)
    }
}
