# IGris project direction

IGris is a dependable, local-first, terminal-native coding-agent orchestrator written in Rust. Its job is to help developers run and supervise multiple coding agents on real software projects, understand what each one is doing, and integrate work with confidence. Task state and logs stay local, IGris collects no telemetry, and developers control sensitive actions and integration.

This is an evolving product reference. Use implementation experience and developer feedback to refine it. See [README.md](../README.md) for the user-facing workflow and [AGENTS.md](../AGENTS.md) for repository rules and security invariants.

## Tasks and delegation

Developers define outcomes and create independent tasks. Agents do the engineering work and make implementation decisions within their assignments. An agent can delegate a bounded subproblem to a child task when parallel work helps. The child reports its changes, evidence, and failures to its parent, which remains accountable for the overall result. Keep delegation explicit and limited enough that a developer can follow who owns each piece of work and how it fits together.

IGris owns task lifecycle, scheduling, concurrency, dependencies, workspaces, execution boundaries, permissions, communication, recovery, and integration. It coordinates independent work and parent-child tasks so the developer can intervene at meaningful points without routing every interaction. Each task has a clear owner, scope, state, and result.

## Developer workflow

1. Describe an objective. IGris selects or launches a suitable agent in the task's workspace and execution boundary. Independent tasks can run in parallel, and agents can delegate suitable child tasks.
2. Follow progress from the keyboard-friendly TUI, the initial primary interface. Inspect logs, steer active work, answer important questions, and decide permission requests. IGris records outcomes and makes interruptions and failures visible.
3. Inspect diffs and verification evidence. Project checks and reviews can provide independent evidence. The report identifies which actions and checks IGris performed and attributes agent claims to the agent.
4. Review the exact change proposed for integration and decide whether it lands.

## Research references

- **OpenAI Symphony** informs continuous orchestration, including issue-driven scheduling, reconciliation, concurrency limits, retry handling, and the boundary between orchestration and agent execution. [Symphony](https://github.com/openai/symphony)
- **Paradev**, formerly Superset, informs developer attention management through separate workspaces, visible activity, notifications, and diff review. Security isolation requires a separate execution boundary. [Paradev](https://github.com/ParadevAI/Paradev)
- **Claude Squad** informs a simple terminal-first experience for managing multiple sessions. Task execution isolation is a separate concern. [Claude Squad](https://github.com/smtg-ai/claude-squad)
- **Parallel Code** informs bounded child tasks, explicit parent-child relationships, and review of delegated work. [Parallel Code](https://github.com/johannesjo/parallel-code)
- **OpenHands** informs the boundaries between agents, tools, workspaces, and execution environments. [OpenHands Software Agent SDK](https://github.com/OpenHands/software-agent-sdk)
- **Toad** informs how one adapter for the Agent Client Protocol reaches many agents, each described by a small definition, and how a terminal interface shows several sessions, their diffs and what needs an answer. It runs agents directly on the host, so isolation, review and integration stay IGris's own, and its AGPL license means learning from its ideas, not its code. [Toad](https://github.com/batrachianai/toad)

IGris combines dependable orchestration, understandable parallel work, terminal simplicity, and isolated execution in a lightweight local application. Revisit these references when a concrete product or engineering question calls for it.

## How development moves forward

Build on the existing Rust codebase and verify how it behaves before choosing work. Prioritize changes that make the end-to-end workflow more useful, reliable, secure, and simple. Keep planning and documentation proportional to the change. Track milestones and actionable work in [GitHub issues](https://github.com/JlassiRafet/IGris/issues), and reconcile them with what has shipped or remains open.

Make routine engineering decisions during implementation. Test and review changes, communicate verified results and genuine blockers, and bring consequential product choices to the developer. Improve the workflow through working software and evidence from actual use.
