# System Overview

Axon is a **personal agent and tactical collaboration platform** for individuals and engineering creators, built around *Knowing Your Intent, Delivering Your Outcome*. It lives in your workspace and cadence, sharing one session history, memory, and skill set across the desktop workbench, phone and tablet, full-screen terminal, and CLI, while deepening its understanding on every interaction.

This page describes product capabilities and boundaries only. For step-by-step instructions, see the documentation links at the end.

---

## 1. Four forms

One runtime powers four interfaces with the same capabilities and different entry points:

| Form | Best for | Typical scenarios |
| --- | --- | --- |
| Axon Desktop | Long-running work you watch and steer | Parallel sessions, task panels, usage and diagnostics boards, model and key settings |
| Axon Mobile | Checking in and following up anywhere | QR pairing to a remote gateway, streaming reads, dual-brain voice, image sharing, question responses |
| Terminal TUI | Continuous work in a terminal | Full-screen conversation, session hotkeys, live status bar readouts |
| CLI | Scripts, automation, one-off tasks | One-shot runs, headless calls, integration into existing pipelines |

These are not separate products: a round started on desktop or mobile can be followed up in the terminal within the same session. Session ownership is explicit (desktop and mobile session lists, TUI `/sessions`, CLI `--session`); the runtime never guesses for you. Mobile does not run model inference on the device; it connects remotely through the gateway. Desktop and mobile can be online simultaneously and see the same session state.

---

## 2. Voice: speak as input, listen as output

Voice is not a separate product and adds no new persona or session type: it is the same assistant and the same session, replacing typing with speaking and screen reading with listening.

- **Continuous conversation**: multiple turns after a single wake-up; interrupt playback at any time or speak over it.
- **Fast foreground replies, background execution**: the foreground voice model handles immediate spoken responses and dispatch. For file I/O, command execution, search, or complex reasoning, Axon acknowledges verbally, hands the job to the background main session, and returns to listening.
- **Spoken governance**: ask about background progress, cancel tasks by voice, and answer pending question cards out loud.
- **One persona**: voice and text share `SOUL.md`, with identical address, demeanor, and non-negotiable invariants.
- **Two providers**: ASR and TTS use bidirectional streaming WebSocket through Volcengine and Alibaba Bailian; changes take effect on save.

Desktop and mobile both offer continuous voice entry; TUI and CLI have no audio entry but share the same session and persona. Full contract: [Voice Capabilities](../voice.md) (中文).

---

## 3. What happens on one request

From pressing Enter to seeing a result, there are five user-visible steps:

1. **Committed on submit**: input is durably recorded first; a dropped connection or closed window never loses the task.
2. **Ordered queueing**: requests queue per workspace and channel, serially within a queue and independently across queues.
3. **Streaming delivery**: model output, tool calls, and progress are pushed as they happen; desktop, mobile, and terminal see increments without refreshing.
4. **Tool execution**: file reads/writes, shell commands, text search, skill loading, and MCP calls appear as cards or lists with visible parameters and results.
5. **Replayable**: the final state, channel of origin, and artifacts of every turn stay in the session for later review and continuation.

Work that spans turns, waits on external results, or needs long-lived hosting is registered as **background work** and continues after you close the interface.

---

## 4. Capability boundaries

**What it does**

- Multi-turn and long conversations, isolated per session and consistent across devices.
- Reads, edits, command execution, and background jobs in your workspace, gated by risk-tiered permissions.
- Layered memory: stable preferences retained long-term, temporary facts recalled on demand; inspectable, editable, deletable, and rebuildable.
- Skill extensions written in Markdown, loaded on demand without permanent context overhead.
- MCP integration over stdio and streamable HTTP, with OAuth authorization and secure credential storage.
- Voice input and speech output (cloud ASR/TTS), with continuous dual-brain voice on desktop and mobile.
- Phone and tablet remote control: QR pairing, encrypted tunneling, offline system push, and notification deep links.
- Scheduled jobs, multi-provider routing and failover, usage boards, and request auditing.

**What it does not assume**

- No built-in model price list: costs display as "Unpriced" until you maintain pricing rules.
- No guessing about unfinished state: requests without terminal evidence stay "In progress".
- No cross-session identity inference: you choose the session explicitly; histories never bleed into each other.

**Where the data lives**

- Sessions, memory, skills, configuration, usage, and other runtime data stay under the local runtime root; uninstalling the app does not delete them automatically.
- Desktop and mobile never read or write runtime data directly; all access goes through gateway APIs bound to the addresses you specify and protected by credentials. Public access uses a per-device key issued by one-time pairing, with TLS and end-to-end encrypted tunneling recommended.
- Conversation content is sent to your chosen model provider only when you initiate inference.

---

## 5. Related documentation

- [Core Concepts](./concepts.md) — user mental model of sessions, interactions, turns, and background work
- [Quick Start](./quickstart.md) — installation, configuration, and first task
- [CLI Reference](./cli.md) — commands and flags
- [Documentation Index](./README.md) — full navigation, including Chinese-only topics
