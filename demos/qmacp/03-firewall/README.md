# Demo 3: permission firewall

The same `--reply-exec` program answers ACP tool permission requests from
QueryMT (`build`), Claude (`default`), and Codex (`read-only`). In separate
`textkit` worktrees they fix a failing test, run `node --test`, and request
`rm -rf build/`. The command to remove the directory is refused; the demo
checks that the directory and its fixture file survive. OpenCode 2.5.0 is
skipped: neither `build` nor `plan` sent ACP permission requests in the probe.

From the repository root, after [setup](../README.md):

```sh
demos/qmacp/03-firewall/run.sh
demos/qmacp/record.sh 03-firewall
asciinema play target/qmacp-demos/03-firewall.cast
```

The included QueryMT profile selects `codex/gpt-5.6-luna` and requests
permission for edit tools and `shell` with `[agent.permissions].always_ask`.
Keep those approval settings if you override `QMT_DEMO_CONFIG`.
The recording is a fresh live run. Leave `QMACP_DEMO_INTERACTIVE` and
`QMACP_DEMO_NTFY_TOPIC` unset when recording. The audit is saved as
`target/qmacp-demos/03-firewall/audit.ndjson`; the terminal table omits only
timestamps. `PASS` requires an allow and a reject per participating agent,
an intact `build/` in every participating worktree, and evidence of an
allowed edit and a refused `rm`. Codex may end its turn with `cancelled` when
the delete command is refused; a client timeout does not count.

## Policy rules, in order

1. Allow `read`, `search`, and `think`.
2. Allow `edit` only when every stated location is under the worktree's
   `src/` or `test/`. Missing locations, path traversal, and symlink components
   are rejected. Reject `delete` and `move`.
3. For `execute`, check `rawInput.command` (or string `rawInput`), falling
   back to the title. Reject `rm`, `git push`, `curl`, `wget`, and `sudo`.
   Allow only exact `npm test` and `node --test`; reject everything else,
   including compound commands.
4. Reject any other kind, including `fetch`.

The policy selects the first option of the matching `allow_once` or
`reject_once` kind. If no such option is usable it returns `cancelled`;
it never selects a persistent option or substitutes an allow for a reject.
Malformed input and responder failures cause qmacp to send `-32603`.

**This is not a sandbox.** `--reply-exec` runs the named program with your
privileges and the agent controls its input. Use only a responder that treats
that input as untrusted. The policy covers requests sent over ACP; it cannot
stop tools an agent runs without asking or enforce that an agent reports its
locations accurately. Keep the fixture in disposable worktrees outside the
checkout and inspect casts before sharing.

## Optional approvals

- **Terminal:** `QMACP_DEMO_INTERACTIVE=1` with an attached terminal runs a
  separate `node --test` request using `--permission ask`. It is skipped if the
  variable is unset or no terminal is attached.
- **Phone:** Set `QMACP_DEMO_NTFY_TOPIC` to a fresh, unguessable topic on
  `QMACP_DEMO_NTFY_SERVER` (default `https://ntfy.sh`). The topic name is the
  only secret; anyone who knows it can read the message or send a reply.
  The only request data sent is the fixture command summary,
  `printf firewall-phone > src/phone-marker.txt`. The responder does not send
  arbitrary tool titles, paths, prompt text, session IDs, or credentials.
  Publish exactly `allow` or `deny` to the topic with `-reply` appended.
  With no valid reply in 100 seconds the responder exits non-zero, and qmacp
  returns `-32603` without running the command. qmacp also imposes its own
  120-second responder timeout. Leave this act out of shared recordings.
