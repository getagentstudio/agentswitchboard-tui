// Exact palette titles. The source check runs before any signed journey.
export const commands = {
  "fork": "Fork session",
  "source": "Open source chat",
  "search": "Search sessions",
  "compact": "Compact session",
  "resume": "Resume queue",
  "send": "Send queued prompt now",
  "delete": "Delete queued prompt",
  "pull": "Pull back queued prompt",
  "rename": "Rename Switchboard session",
  "reconnect": "Reconnect (F8)"
} as const;
export type CommandTitle = (typeof commands)[keyof typeof commands];
