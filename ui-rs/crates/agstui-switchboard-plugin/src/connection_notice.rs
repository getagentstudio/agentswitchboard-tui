use opencode_plugin_abi::{Node, Span};
pub(super) fn loss_rows(ms: u64, closed: bool) -> Vec<Node> {
    use agstui_projection::router_reason_words;
    let line = if closed {
        router_reason_words::relay_lost(ms)
    } else {
        router_reason_words::lost(ms)
    };
    let mut rows = Vec::new();
    let mut rest = line.as_str();
    while let Some((first, second)) = rest.split_once(". ") {
        rows.push(Node::text([Span::new(format!("{first}.")).bold()]));
        rest = second;
        if !closed {
            break;
        }
    }
    rows.push(Node::text([Span::new(rest).bold()]));
    rows
}

pub(super) fn router_rows(ms: u64, count: usize) -> Vec<Node> {
    let mut lines = vec![
        "The Router on this Mac hasn't answered".to_owned(),
        format!("since {:02}:{:02}.", ms / 3600000 % 24, ms / 60000 % 60),
    ];
    if count > 0 {
        lines.push(if count == 1 {
            "1 prompt is kept. The app checks what".into()
        } else {
            format!("{count} prompts are kept. The app checks what")
        });
        lines.push(
            if count == 1 {
                "became of it when the Router answers."
            } else {
                "became of them when the Router answers."
            }
            .into(),
        );
    }
    lines
        .into_iter()
        .map(|line| Node::text([Span::new(line).bold()]))
        .collect()
}

pub(crate) const RETURNING: &str = "Connection is back. Reading what happened …";
