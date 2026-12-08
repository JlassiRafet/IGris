# Guidance for AI agents working in this repository

- Read `README.md` and `CONTRIBUTING.md` first. Run the four checks in CONTRIBUTING before you say a change is done.
- Tests first: a change in behaviour starts with a failing test.
- Pin new dependencies exactly and keep `cargo deny check` green. Prefer the standard library.
- `preview/pipeline/` is the only copy of the pipeline page; `scripts/preview.py` records it for the README animation. Never fork it.
- Never write secrets, tokens or personal paths into the repository. This repository is public.
- The terminal app (`igris` with no arguments) stores no secrets and runs only programs and command shapes fixed in the code (runtime data arguments include the task text, the `herdr.machine` setting, the chosen agent's name, paths, task ids and commit SHAs): `igris`, `herdr`, `git`, the scan's probes, the login and check commands of the agents in its catalog, and documented install commands. Task text is data passed as ONE argument, never a shell command or program name. Strip escape sequences from outside text before drawing it. Approval happens only through a confirm box naming the task and exact commit, default No. Without a terminal on stdin and stdout it prints usage and exits 2.
