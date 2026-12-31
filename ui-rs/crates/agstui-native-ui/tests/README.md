The integration suite runs the native shell on a headless OpenTUI host with a real Unix socket pair. The scripted gateway uses a stepped clock to check the model and duration on live answers, prompts during a running turn, and the four recorded Claude tool updates at 120, 80 and 48 columns. The release-only decoder check requires the pinned video-disabled archive. Signed terminal and live staging evidence are separate gates.

The prompt catalog cases drive keys through the native composer and check requests at the relay. They cover missing or late choices, a folder distinct from Home, Codex, older Routers, picker refresh counts, queueing, commands and skills. The Home cases check first-prompt navigation and draft recovery with another tab open.

`login_recovery` checks signed-out and link-up recovery, including timer cancellation and Home controls. `destination_choices` checks named workspaces, launch-folder reuse, explicit folder selection, and model and effort changes through the FD 3 relay.

The attachment cases use in-memory OpenCode drafts and the FD 3 relay. They check the basename and encoded digest, submission order, replay after a lost finalize reply, file limits, refusals, Escape and Ctrl+C, and a pulled-back file across ten minutes on the injected clock. They do not read the host clipboard.

The PDF refusal cases paste `fixtures/reader notes.pdf` through OpenCode’s composer and also restore a draft with a PDF and an image. They check the local path retry and both remote notices at 48 and 80 columns without touching the clipboard.

The unit and integration shells share `support/shell_schedule.rs`. Each nextest process enters a single Tokio worker before building the app. On Linux the test thread selects one permitted CPU and the worker inherits it. The UI, async worker and scripted relay yield at seeded points. A failing run prints the seed. Set `SHELL_SCHEDULE_SEED` to repeat those draws, or `SHELL_SCHEDULE_WORKERS=2` to compare with the default OpenTUI pool. OS interleaving can still vary. The shell deadline remains a final guard. Only the injected clock or explicit events move scripted state.

The picture cases include a 256 KiB padded PNG payload, a direct relay measurement and a full composer journey. The delayed-subscription cases hold the event request until a first or retried picture submission has succeeded. They require one creation, one accepted prompt and the created chat's transcript.
