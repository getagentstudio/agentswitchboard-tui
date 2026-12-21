const namedKeys = new Map<string, string>([
  ["Enter", "\r"],
  ["Escape", "\x1b"],
  ["Tab", "\t"],
  ["BTab", "\x1b[Z"],
  ["Space", " "],
  ["BSpace", "\x7f"],
  ["Home", "\x1b[H"],
  ["End", "\x1b[F"],
  ["PageUp", "\x1b[5~"],
  ["PPage", "\x1b[5~"],
  ["PageDown", "\x1b[6~"],
  ["NPage", "\x1b[6~"],
  ["F1", "\x1bOP"],
  ["F2", "\x1bOQ"],
  ["F3", "\x1bOR"],
  ["F4", "\x1bOS"],
  ["F5", "\x1b[15~"],
  ["F6", "\x1b[17~"],
  ["F7", "\x1b[18~"],
  ["F8", "\x1b[19~"],
  ["F9", "\x1b[20~"],
  ["F10", "\x1b[21~"],
  ["F11", "\x1b[23~"],
  ["F12", "\x1b[24~"],
]);
const cursorKeys = new Map([
  ["Up", "A"],
  ["Down", "B"],
  ["Right", "C"],
  ["Left", "D"],
]);
const utf8 = new TextEncoder();

export function encodeTerminalKeys(
  keys: readonly string[],
  options: { readonly cursorKeysApp?: boolean } = {},
): Uint8Array {
  const parts: string[] = [];
  const tokens = keys.values();
  for (const key of tokens) {
    if (key === "-l") {
      const literal = tokens.next();
      if (literal.done) throw new Error("-l requires a following literal token");
      parts.push(literal.value);
    } else if (/^C-[a-zA-Z]$/.test(key)) {
      parts.push(String.fromCharCode(key.toUpperCase().charCodeAt(2) - 64));
    } else {
      const cursor = cursorKeys.get(key);
      parts.push(
        cursor ? (options.cursorKeysApp ? "\x1bO" : "\x1b[") + cursor : (namedKeys.get(key) ?? key),
      );
    }
  }
  return utf8.encode(parts.join(""));
}

export function encodeBracketedPaste(text: string, bracketedPasteEnabled: boolean): Uint8Array {
  return utf8.encode(bracketedPasteEnabled ? "\x1b[200~" + text + "\x1b[201~" : text);
}
