import type { RouterItem } from "#gateway/contract/generated-contract";

function parseMetadata(text: string): unknown {
  try {
    return JSON.parse(text);
  } catch {
    return undefined;
  }
}

export function isHiddenSessionMetadataItem(body: RouterItem["body"]): boolean {
  if (body.kind !== "session") return false;
  const content = body.body;
  if (content.kind === "other") {
    return content.sourceKind === "usage" || content.sourceKind === "sessionInfo";
  }
  if (content.kind !== "notice" || !content.text.startsWith("{")) return false;
  const notice = parseMetadata(content.text);
  return (
    typeof notice === "object" && notice !== null &&
    "availableCommands" in notice && Array.isArray(notice.availableCommands)
  );
}

export function extractSessionInfoTitle(body: RouterItem["body"]): string | undefined {
  if (body.kind !== "session") return undefined;
  const content = body.body;
  if (content.kind !== "other" || content.sourceKind !== "sessionInfo" || !content.text) {
    return undefined;
  }
  const info = parseMetadata(content.text);
  if (typeof info !== "object" || info === null || !("title" in info)) return undefined;
  return typeof info.title === "string" ? info.title.trim() || undefined : undefined;
}
