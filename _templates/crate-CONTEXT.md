# {crate} - {the job in five words}

One job: {the single thing this crate does}. Owner: whichever task PLAN §6 names; other tasks don't edit it.

## Inputs
- Interfaces: `crates/contracts/src/{files}.rs` ({which types})
- Uses crates: {list, or "none"}
- Design: {C§ / T§ / PLAN § sections, the same as the task's `Reads:` line}

Do NOT load: other crates' internals, the whole reference HTML.

## Process
- {two or three lines: what it does, the rules it must keep}

## Outputs
- Public API: {main functions or types other crates call}
- Files it writes at runtime: {paths, or "none"}

## Check
`cargo test -p {package}` plus the done-check of the task that changed it (PLAN §6).
