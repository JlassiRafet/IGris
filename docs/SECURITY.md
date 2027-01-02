# Security policy

IGris runs coding agents on your machine, so flaws in how it contains them matter. Thank you for reporting them privately.

## Reporting a vulnerability

Please don't open a public issue, pull request or discussion for a security problem.

Report it through GitHub's private vulnerability reporting: open the repository's **Security** tab and choose **Report a vulnerability**, or go straight to <https://github.com/JlassiRafet/IGris/security/advisories/new>. Only you and the maintainers can see the report.

Please include:
- the IGris version (`igris version`) and your OS;
- what you did, what happened, and what you expected;
- the smallest steps or files that reproduce it.

Never include real API keys, tokens or passwords in a report; replace them with placeholders.

## What to expect

IGris is maintained by one person, so replies take time. I aim to acknowledge a report within 7 days, keep you posted while it's being fixed, and credit you in the advisory unless you'd rather not be named. Please give me a reasonable time to ship a fix before you disclose the issue publicly.

## Supported versions

Only the newest release gets security fixes. IGris is pre-1.0, so a fix ships in a new release rather than a backport.

## Scope

In scope, for example:
- an agent, or a command it runs, reading or writing outside what its task allows;
- anything that approves an action without your answer, or lets an agent land its own work;
- secrets (API keys, tokens) written to logs, the task database, output or the agent's view;
- file operations by IGris that follow a link out of its own folders;
- control sequences from agent output reaching your terminal.

Out of scope: problems in the agents themselves (report those to their vendors), and attacks that need someone who already controls your user account.

The sandbox that contains real agents is not in a release yet; until it is, a release runs only the built-in fake agent.
