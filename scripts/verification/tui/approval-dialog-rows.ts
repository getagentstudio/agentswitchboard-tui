// What the approval dialog draws between its heading and its divider, read from a terminal frame.

const agentBar = "│ ";
const ownLabels = ["The agent asks:", "Exact request:", "Its description:"] as const;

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
  return body.filter(
    (row) => !`${row} `.startsWith(agentBar) && !ownLabels.some((label) => label === row),
  );
}

/** The agent's text without bars, labels and spaces: soft wrapping may break inside a word. */
export function agentText(body: readonly string[]): string {
  return body
    .filter((row) => `${row} `.startsWith(agentBar))
    .map((row) => row.slice(agentBar.length))
    .join("")
    .replace(/\s+/g, "");
}
