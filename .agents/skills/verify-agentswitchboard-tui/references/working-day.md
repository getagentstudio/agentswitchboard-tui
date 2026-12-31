# The working day

1. Start the app and see the chats. Note the time it took.
2. Start a chat with Claude, send a prompt with Enter right after the last letter, read the answer.
3. The same with Antigravity.
4. The same with Codex.
5. Go to another chat and back. Both are complete, and text not yet sent is still there.
6. Add a small picture and one of about 3 MB, and send them.
7. Allow one command and refuse one. The allowed one ran, the refused one did not.
8. Answer a question with two text fields.
9. The Router restarts in the middle of an answer. The chat goes on by itself.
10. Stop a running answer. It stops at once, and the next prompt is accepted.
11. Every word a person can type does what the command table says. Nothing does nothing.
12. Leave a chat open for half an hour, then go on. It answers as before, without a new window.
13. While the gateway holds an older complete session list, start the app with `--session <id>` and `--session <name>` for a newly created external chat, with a missing id (it must state it was not found, name the Mac(s) checked, and offer the session list), and with an id that lives on the other Mac.

A step fails when the person waits without a word on the screen, loses text, or sees something that isn't true.

Not yet shown to work in recorded preview runs: step 4 (Codex — `notRun` while the app does not offer starting a Codex chat), step 5's unsent draft check (not driven by `preview.ts`), step 8 (two-field free-text question — failing in preview), and steps 10–13 (not automated in `preview.ts`).
