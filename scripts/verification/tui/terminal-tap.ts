/** Send one left-button press and release using one-based SGR terminal coordinates. */
export function terminalTap(frame: string, label: string): string {
  const rows = frame.split("\n");
  for (let index = rows.length - 1; index >= 0; index--) {
    const row = rows[index] ?? "";
    const start = row.lastIndexOf(label);
    if (start < 0) continue;
    const column = 1 + Bun.stringWidth(row.slice(0, start)) + (label.length > 1 ? 1 : 0);
    const event = `\x1b[<0;${column};${index + 1}`;
    return event + "M" + event + "m";
  }
  throw new Error(`Missing tap target: ${label}`);
}
