import { mkdirSync, readdirSync, writeFileSync } from "node:fs";
import { join, relative, resolve } from "node:path";
import { clientCaptions } from "./client-journeys.ts";
import { commandStates } from "./slice3-command-driver.ts";

const expected = new Map<string, string>([
  ["refused-actions", "Ask to undo a message. The refusal explains that undo is unavailable."],
  ["fork-refused", "Ask to copy a session. The refusal explains that this agent cannot copy it."],
  ["lost-gateway", "Disconnect the gateway. The loss time and the last transcript stay visible."],
  ["text-only-refusal", "Paste an image and send. The notice names the file and the draft remains."],
  ["queue-paused", "Restart with three waiting prompts. Each visible prompt says why it waits."],
  ["archived-read-only", "Ask a side question in an archive. The draft remains available."],
  ["item-at-limit", "Open the largest supported item. Its last line is visible."],
  ["item-over-limit", "Open an oversized item. The screen explains the interruption."],
  ["changed-while-away", "Switch back after a change. The refreshed transcript is visible."],
  ["approval-spoof", "Review an approval. Control characters are visible as escapes."],
  ["approval-spoof-end", "Scroll to the end of the approval. The decision stays bound to the request."],
  ["start", "Review the complete tool request. Decline is available immediately."],
  ["declined", "Decline the first request and see the next tool request."],
  ["middle", "Page through the changes. Allow stays locked until the last row."],
  ["end", "Read the final path and attachment before allowing."],
  ["allowed", "After Allow, only the request this client cannot display remains."],
  ["not-shown", "An unsupported request has no decision keys."],
  ["separate-approvals", "Decide in one session. The other session still has its own request."],
  ["oldest-jump", "Jump to the oldest match. The item appears with its context."],
  ["hit-in-context", "Choose a search hit. The selected row is visible."],
  ["depth-600", "Choose a match at the depth limit. It opens."],
  ["depth-601", "Choose a deeper match. The refusal explains the limit."],
  ["picker", "Open /sessions. The current session is selected."],
  ["transcript", "Resize the session. The transcript stays in order."],
  ["recorded-turns-1", "Page through recorded turns. Tools and changes appear in order."],
]);
for (const [key,caption] of clientCaptions) expected.set(key,caption);
expected.set("workspace-choice","Open /folder. The list lets you select the workspace.");
expected.set("start-waiting","Enter holds the first prompt while the Mac answers. Escape keeps the draft.");
expected.set("start-unknown","Lose the first reply. Enter asks again with the same operation.");
const captions = [
  "Open side chat. The question field is empty.", "Ask a question. The answer is pending.",
  "Wait for the answer. It appears beside the transcript.", "Ask in an archive. The question stays.",
  "Copy the answer. The copy notice appears.", "Compact an idle session. The transcript confirms compaction.",
  "Compact during a turn. The notice explains when to retry.", "Copy a session. Its child opens.",
  "Request an unsupported copy. The parent remains open.", "Close a session. It can be reopened.",
  "Request archive. Cancel is selected and no filter appears.", "Open /sessions. Archived sessions are hidden.",
  "Show archived sessions. The ended session appears.", "Return to the session. Its history remains visible.",
];
commandStates.forEach((state, index): void => { expected.set(state, captions[index] ?? state); });

function escapeHtml(text: string): string {
  return text.replaceAll("&","&amp;").replaceAll("<","&lt;").replaceAll(">","&gt;").replaceAll('"',"&quot;");
}

const comparisons = new Set(["07-compact-busy","09-fork-refusal","11-archive-dialog","item-over-limit","refused-actions","fork-refused","lost-gateway","queue-paused","text-only-refusal"]);
export function contactSheet(
  folder: string,
  inputs: readonly string[],
  listFiles: (input: string) => string[] = readdirSync,
): string {
  const before = new Map<string,Map<string,string>>();
  const rows = new Map<string, Map<string, string>>();
  for (const key of expected.keys()) rows.set(key, new Map());
  const grids = new Set(["48x24", "80x30", "120x36"]);
  for (const input of inputs) {
    for (const file of listFiles(input).sort()) {
      const match = /^(?:[0-9a-f]{12}-(.+)-(\d+x\d+)|(\d+x\d+)-(.+))\.png$/.exec(file);
      const state = match?.[1] ?? match?.[4] ?? (file === "primary-transcript.png" ? "transcript" : undefined);
      const grid = match?.[2] ?? match?.[3] ?? (file === "primary-transcript.png" ? "120x36" : undefined);
      if (!state || !grid) continue;
      const group = file.startsWith("3f72825") ? before : rows;
      if (group === before && !comparisons.has(state)) continue;
      const cells = group.get(state) ?? new Map<string,string>();
      if (cells.has(grid)) throw new Error(`Duplicate picture for ${state} at ${grid}`);
      cells.set(grid, relative(folder, join(input,file)));
      group.set(state,cells);
      grids.add(grid);
    }
  }
  const widths = [...grids].sort((a,b) => parseInt(a,10)-parseInt(b,10));
  const rank = (name: string): number => /refus|lost|empty|long|limit|depth|error|busy|paused|spoof/.test(name) ? 0 : 1;
  const body = [...rows].sort(([a],[b]) => rank(a)-rank(b)).map(([state,cells]) => {
    const caption = expected.get(state) ?? (state.startsWith("recorded-turns-") ? expected.get("recorded-turns-1") : state);
    const pictures = widths.map((grid) => {
      const image = (path: string | undefined): string => {
        const url = path?.split("/").map(encodeURIComponent).join("/");
        return url ? `<a href="${url}"><img loading="lazy" alt="${escapeHtml(state)} at ${grid}" src="${url}"></a>` : "<span>Missing</span>";
      };
      const original = comparisons.has(state) ? `<p>Before</p>${image(before.get(state)?.get(grid))}<p>After</p>` : "";
      return `<figure><figcaption>${grid}</figcaption>${original}${image(cells.get(grid))}</figure>`;
    }).join("");
    return `<section><h2>${escapeHtml(state)}</h2><p>${escapeHtml(caption ?? state)}</p><div>${pictures}</div></section>`;
  }).join("");
  return `<!doctype html><meta charset="utf-8"><title>Switchboard client captures</title><style>body{font:16px system-ui;background:#121721;color:#eef3fc;margin:2rem}section{border-top:1px solid #485669;padding-bottom:2rem}div{display:flex;gap:1rem;overflow:auto}figure{margin:0;flex:1 0 240px}figcaption{margin-bottom:.6rem;color:#accef8}img{width:100%}span{color:#bcc5d0}</style><h1>Switchboard client captures</h1>${body}`;
}

if (import.meta.main) {
  const [destination,...sources] = Bun.argv.slice(2);
  if (!destination) throw new Error("Provide a captures folder, then the three driver capture folders");
  const folder = resolve(destination);
  mkdirSync(folder,{recursive:true});
  writeFileSync(join(folder,"index.html"),contactSheet(folder,sources),{mode:0o600});
}
