# Core Concepts

This page explains Axon's core terms in user language so you can tell which layer any piece of information belongs to, and map behavior consistently across desktop, mobile, terminal, and CLI.

---

## 1. One consistent assistant

Axon is the same assistant in all four interfaces, not four personas. Its understanding of you is assembled from four configuration layers, from most to least stable:

| Layer | Location | Role |
| --- | --- | --- |
| Persona definition | `$HOME/.axon/SOUL.md` | Identity, background, non-negotiable invariants, expression baseline; stable across workspaces |
| Persona state | Maintained by the runtime, evolves with use | Mode, familiarity, and correction cues; updated after each turn settles |
| User-level rules | `$HOME/.axon/AGENTS.md` | Global behavioral rules you want always enforced |
| Workspace instructions | `<workspace>/AGENTS.md` | Project-specific conventions active only in that workspace |

The first two keep expression consistent; the last two make it relevant to a specific project. Persona state changes affect only how the current turn is phrased and never rewrite your stable persona definition. Voice foreground and text chat read the same persona definition, differing only in output form.

Fields and write rules: [Persona System](../persona.md) (中文).

---

## 2. Sessions, turns, and interactions

Three terms that are easy to conflate:

- **Session**: an independent history. Sessions are completely isolated from one another. The desktop sidebar, mobile session drawer, TUI `/sessions`, and CLI `--session` all operate on sessions.
- **Turn**: one complete round trip within a session, from your input to the terminal state of that round. Usage, latency, and origin channel are tracked per turn.
- **Interaction**: the registration record of one input. It is the evidence for why a turn was executed and determines which interface receives the result.

```text
Session A
 ├── Turn 1  (origin: Desktop)    Completed
 ├── Turn 2  (origin: Mobile)     Completed
 └── Turn 3  (origin: Terminal)   In progress
```

One session can be driven by different channels: two turns on desktop, one on mobile, then continue in the terminal. Each turn records its origin rather than labeling the entire session with one channel.

---

## 3. Immediate answers and background work

Axon treats "finish now" and "keep running for a while" differently:

- **Immediate answer**: Q&A, a single code edit, or a status lookup, delivered within the current turn, which then reaches a terminal state.
- **Background work**: tasks that span turns, wait for external results, or need long-lived hosting are registered as a durable commitment (Goal) and scheduled continuously in the background.

Three user-visible properties of background work:

1. **Closing the UI does not interrupt it**: work continues when the window is closed, the terminal exits, or the phone locks.
2. **You can pick up where you left off**: reopening replays the events and artifacts produced in the meantime, with no need to re-ask.
3. **There is only one result**: the same work is never executed twice; when state is uncertain it is explicitly marked "Unknown state" rather than guessed as success.

The Goals board on desktop and mobile displays these goals and their execution sessions read-only; it does not edit the ledger or provide start/stop/message entry points.

---

## 4. Workspaces

A workspace is the directory you are working in. It determines three things:

- **Context scope**: files, rules, and skills from the current project are brought into context.
- **Concurrency boundary**: requests queue by workspace and channel, serially within a queue and in parallel across queues.
- **History ownership**: without `--session`, the CLI assigns a session based on the working directory; to resume an older session across directories, pass `--session` or `--continue` explicitly.

Sessions and workspaces are not one-to-one: a workspace can hold many sessions, and one session can be continued from different channels. Mobile only displays workspaces and sessions on the remote host and never changes their ownership.

---

## 5. Context and memory

To keep long conversations on track without stuffing irrelevant data into every request, context is assembled in three layers:

| Layer | Content | Change frequency |
| --- | --- | --- |
| Stable prefix | System settings, persona, global rules, long-term preferences | Almost never |
| Session history | Confirmed valid turns in this session | Appended per turn |
| Dynamic tail | Current workspace rules, project skills, runtime facts, on-demand recalled memory | Every turn |

Memory has two scopes:

- **Personal memory**: preferences and identity facts shared across all workspaces.
- **Workspace memory**: technical decisions and constraints belonging to one project.

Admission, governance, self-healing, and retention: [Memory Management](../memory-management.md) (中文).

---

## 6. Tools and permissions

Tools are how Axon acts. Every call goes through one uniform verdict before execution:

- **Allowed**: execute immediately; process and result appear as a card or list.
- **Forbidden**: stop with a reason and leave an audit trail; the UI shows which rule blocked it.

Built-ins cover four areas: file reads/writes and precise edits, text and regex search, shell execution and background jobs, and interactive questions and plans. Extensions come from MCP servers and Skills: [MCP Integration](../mcp.md) and [Skill System](../skills.md) (中文).

Tool parameter contracts: [Built-in Tool Contract](../tool-schema.md) (中文).

---

## 7. Background service

Desktop, mobile, and terminal do not run inference themselves; they connect to the daemon:

- **Gateway**: exposes HTTP endpoints and event streams for clients to fetch sessions, tasks, metrics, and configuration.
- **Scheduling**: claims tasks serially per workspace with bounded cross-workspace concurrency.
- **Automation**: fires periodic tasks such as usage aggregation and memory governance.
- **Delivery**: returns long-lived work results to the originating channel.

This boundary is a product feature, not an implementation detail: neither desktop nor mobile reads or writes runtime data directly, all requests pass through the gateway, and credentials and permissions are decided only server-side. For public access, mobile uses a dedicated per-device key issued by one-time pairing, with optional zero-config tunneling and end-to-end encryption.

---

## 8. Related documentation

- [System Overview](./overview.md) — product positioning and capability boundaries
- [Quick Start](./quickstart.md) — installation and first use
- [CLI Reference](./cli.md) — commands and parameters
- [Documentation Index](./README.md) — full navigation, including Chinese-only topics
