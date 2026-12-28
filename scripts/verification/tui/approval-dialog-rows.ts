// What the approval dialog draws between its heading and its divider, read from a terminal frame.

const agentBar = "│ ";
const ownLabels = [
  "The agent asks:", "Exact request:", "Its description:", "Shortened by an older version.",
  "Tool:", "Input:", "Input, as sent:", "Field:", "Field: (empty name)", "Field: (only spaces)",
  "The agent didn't say what the input is.", "The agent adds:", "Places:", "Not shown here:",
  "This Mac's Switchboard is too old to show this request.", "Update it, or answer on the web.",
];

const numbered = /^(?:Change \d+ of \d+ ·|New file ·|Line \d+ ·|The agent adds \(\d+ of \d+\):)$/;
const attachment = /^(?:image|audio|resource|terminal)(?: · \d+(?:\.\d+)? (?:B|KB|MB))?(?: ·)?$/;
const empty = /^(?:[+-] )?\((?:empty|only spaces)\)$/;

// A supplied field name or path can follow its label on the same row.
// Check the part left of the bar, never the agent's text to its right.
export function approvalLabel(row: string): string {
  const marker = /│(?: |$)/.exec(row);
  return (marker ? row.slice(0, marker.index) : row).trim();
}

export type DialogRows = {
  /** Every row between the heading and the divider, without the space on its right. */
  readonly body: readonly string[];
  /** Rows still below, as the divider says. */
  readonly below: number;
};

/** Undefined while the frame shows no dialog with this heading and a divider. */
export function dialogRows(frame: string, heading: string): DialogRows | undefined {
  const rows = frame.split("\n");
  const top = rows.findIndex((row) => row.includes(heading));
  const left = rows[top]?.indexOf(heading) ?? -1;
  if (left < 0) return undefined;
  const inside = rows.slice(top + 1).map((row) => row.slice(left));
  const end = inside.findIndex((row) => /^─{2}/.test(row));
  if (end < 0) return undefined;
  const divider = /^──(?: ↓ (\d+) more below )?─*/.exec(inside[end] ?? "");
  const width = divider?.[0].length ?? 0;
  return {
    body: inside.slice(0, end).map((row) => row.slice(0, width).trimEnd()),
    below: Number(divider?.[1] ?? 0),
  };
}

/** Adds a later page to the rows read so far. Two pages overlap by the rows they both show. */
export function addPage(read: readonly string[], page: readonly string[]): readonly string[] {
  for (let shared = Math.min(read.length, page.length); shared > 0; shared--) {
    if (page.slice(0, shared).every((row, index) => row === read[read.length - shared + index])) {
      return [...read, ...page.slice(shared)];
    }
  }
  return [...read, ...page];
}

/** Rows that are neither the agent's, behind its bar, nor one of Switchboard's labels. */
export function unattributedRows(body: readonly string[]): readonly string[] {
  const unknown: string[] = [];
  for (let index = 0; index < body.length; index++) {
    const row = body[index] ?? "";
    let label = approvalLabel(row);
    if (!label && row.includes("│")) continue;
    while (index + 1 < body.length && ownLabels.some((text) => text.startsWith(label + " "))) {
      const next = body[index + 1] ?? "";
      if (next.includes("│") || !ownLabels.some((text) => text.startsWith(label + " " + next.trim()))) break;
      label += " " + next.trim();
      index++;
    }
    if (!ownLabels.includes(label) && !numbered.test(label) && !attachment.test(label) && !empty.test(label)) unknown.push(row);
  }
  return unknown;
}

/** The agent's text without bars, labels and spaces: soft wrapping may break inside a word. */
export function agentText(body: readonly string[]): string {
  return body
    .filter((row) => `${row} `.startsWith(agentBar))
    .map((row) => row.slice(agentBar.length))
    .join("")
    .replace(/\s+/g, "");
}

/** Observe the same request across the reader's decision interval. */
export function shownForDecision(heading: string, now: () => number): (frame: string) => boolean {
  let first: number | undefined;
  return (frame) => {
    if (!frame.includes(heading)) {
      first = undefined;
      return false;
    }
    const at = now();
    first ??= at;
    return at - first >= 700;
  };
}
