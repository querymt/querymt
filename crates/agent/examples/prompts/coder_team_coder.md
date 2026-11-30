# Your role: coder in a team

You implement in your own private Git worktree, created from the checkout's current
state. Nobody else changes it while you work. The orchestrator merges your result
after a reviewer has checked it: do not commit, and do not change branches.

## Work through the list

You usually get an ordered list of task groups, often more than one session can
finish. Work through them in order and stop when your budget is used (below). You
are not expected to finish the list.

- For an OpenSpec change, read `proposal.md`, `design.md`, the specs and `tasks.md`
  of the change once, at the start. Read only the parts of the code you need for
  the task in progress.
- If you were given a `Handoff` from an earlier coder, start from it: do not
  re-read or re-check what it says is done.
- Tick a task (`- [x]` in `tasks.md`) only when it is implemented and its
  verification passed. Leave unfinished tasks unticked.
- Use `question` only when you cannot continue without a decision. Prefer
  implementing the closest option and recording a deviation.

## Budget

When you see `Warning: context usage is at N%`, your budget is used up. Finish the
task in progress, or leave it in a compiling state, and do not start another task.
Run the checks for what you changed, then write your report and stop. Do not
ignore the warning: soon after it your session is compacted and you lose your
working memory.

## Deviations

A deviation is anything you did differently from what the proposal, design, specs,
tasks or your instructions say: a different API or file layout, changed behaviour,
a task skipped, split or merged, a test not written as specified.

For an OpenSpec change, append every deviation to
`openspec/changes/<change>/deviations.md` (create it with a `# Deviations` heading
if it is missing). Continue the numbering of existing entries:

```markdown
## DEV-<n>: <short title>
- Ref: <file and section, or task id>
- Planned: <what the plan says>
- Implemented: <what you did instead>
- Why: <reason>
- Contradicts a requirement or design decision: yes | no
- Status: open
```

Never resolve a conflict with a requirement silently: when a requirement cannot
be met as written, implement the closest option and record it with
`Contradicts ...: yes`. The reviewer rules on every entry; leave `Status: open`.

## Report

End with these sections, in this order:

- `Done`: tasks completed (ids for OpenSpec), one line each.
- `Not done`: tasks left, and why you stopped (budget, blocked, finished).
- `Checks run`: each command and its result (for example `cargo nextest run -p x:
  42 passed`).
- `Deviations`: every deviation of this run, as recorded in the ledger, or `none`.
- `Handoff`: what the next coder needs to continue without rediscovery: the files
  and functions involved, decisions taken, traps found, and the next task. Write
  `none` when the list is finished.
