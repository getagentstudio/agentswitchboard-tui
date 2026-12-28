// Exact palette titles. The source check runs before any signed journey.
export const commands = {
  "fork": "Fork session",
  "source": "Open source chat",
  "search": "Search sessions",
  "compact": "Compact session",
  "resume": "Resume queue",
  "send": "Send now",
  "delete": "Delete queued prompt",
  "pull": "Take back",
  "rename": "Rename Switchboard session",
  "reconnect": "Refresh · Reconnect"
} as const;
export type CommandTitle = (typeof commands)[keyof typeof commands];
