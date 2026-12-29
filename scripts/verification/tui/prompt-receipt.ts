// The fixture's event number also advances on approval decisions and turns.
// Compare only complete log lines and retain the full u64 precision.
export function hasNewPromptReceipt(log: string, beforeEnter: number): boolean {
  const prior = log.slice(0, beforeEnter);
  let newest: bigint | undefined;
  for (const match of prior.matchAll(/^fixture-(?:observe-open|published|command|refused) [^\n]*?\b(?:sequence|receipt)=(\d+)\b.*\n/gm)) {
    const value = BigInt(match[1] ?? '0');
    if (newest === undefined || value > newest) newest = value;
  }
  const receipt = /^fixture-command [^\n]*?\baction=autoPrompt receipt=(\d+)\s*\n/m.exec(log.slice(beforeEnter));
  return newest !== undefined && receipt !== null && BigInt(receipt[1] ?? '0') > newest;
}
