/** Send one left-button press and release using one-based SGR terminal coordinates. */
export function terminalTap(frame: string, label: string): string {
  const rows = frame.split("\n");
  // An open window owns the tap. A tap on the same word behind it would only close the window.
  const framed = rows.flatMap((row, index) => (/^\s*│.*│\s*$/.test(row) && row.includes(label) ? [index] : []));
  const order = framed.length ? framed.reverse() : [...rows.keys()].reverse();
  for (const index of order) {
    const row = rows[index] ?? "";
    const start = row.lastIndexOf(label);
    if (start < 0) continue;
    const column = 1 + Bun.stringWidth(row.slice(0, start)) + (label.length > 1 ? 1 : 0);
    const event = `\x1b[<0;${column};${index + 1}`;
    return event + "M" + event + "m";
  }
  throw new Error(`Missing tap target: ${label}`);
}
