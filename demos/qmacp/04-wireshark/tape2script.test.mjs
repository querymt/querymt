import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';

const converter = join(import.meta.dirname, 'tape2script.mjs');
const lib = join(import.meta.dirname, '../lib.sh');
const hasQmacp = spawnSync('qmacp', ['--version']).status === 0;

function run(command, args, options) {
  const result = spawnSync(command, args, { encoding: 'utf8', timeout: 20000, ...options });
  assert.equal(result.status, 0, `${command}: ${result.error ?? result.stderr}\n${result.stdout}`);
  return result;
}

function scratch(t) {
  const path = mkdtempSync(join(tmpdir(), 'tape2script-'));
  t.after(() => rmSync(path, { recursive: true, force: true }));
  return path;
}

const request = (id, method, params = {}) => ({ jsonrpc: '2.0', id, method, params });
const response = (id, result) => ({ jsonrpc: '2.0', id, result });
const chunk = text => ({
  jsonrpc: '2.0', method: 'session/update', params: {
    sessionId: 's1', update: { sessionUpdate: 'agent_message_chunk', content: { type: 'text', text } },
  },
});
const ndjson = rows => rows.map(row => JSON.stringify(row)).join('\n') + '\n';

test('converts the chosen agent connection and pairs requests by id', t => {
  const dir = scratch(t);
  const tape = join(dir, 'input.ndjson');
  const notify = { ...chunk('quote: " \\ newline\n'), _meta: { keep: null } };
  const params = { sessionId: 's1', cwd: '/original', prompt: [{ type: 'text', text: 'Read it' }] };
  const agent = (dir, frame, n = 2) => ({ conn: 'agent', dir, n, frame });
  writeFileSync(tape, ndjson([
    agent('out', request(1, 'initialize'), 1), agent('in', response(1, { protocolVersion: 9 }), 1),
    agent('out', request(1, 'initialize')), agent('in', response(1, { protocolVersion: 1, missing: null })),
    { ...agent('out', request(5, 'ignored')), conn: 'client' },
    agent('out', request(2, 'session/prompt', params)),
    agent('out', request('2', '_other')),
    agent('in', { jsonrpc: '2.0', id: '2', error: { code: -32601, message: 'other' } }),
    agent('in', notify), agent('in', request(2, '_fixture/check', { unused: null, keep: 7 })),
    agent('out', response(2, { clientResponse: true })),
    agent('in', response(2, { answer: ['first', null], nested: { missing: null } })),
    agent('out', request(3, 'session/prompt', { ...params, cwd: '/different' })),
    agent('in', response(3, { answer: 'duplicate' })),
    agent('out', request(4, '_unanswered')),
  ]));
  const { stdout, stderr } = run(process.execPath, [converter, tape, '--conn', '2']);
  assert.match(stdout, /\[initialize\]\n"protocolVersion" = 1\n/);
  assert.match(stdout, /method = "session\/prompt"\nmatch = \{ "\/sessionId" = "s1", "\/prompt\/0\/text" = "Read it" \}/);
  assert.ok(stdout.includes(`raw = [${JSON.stringify(JSON.stringify(notify))}]`));
  assert.match(stdout, /requests = \[\{ "method" = "_fixture\/check", "params" = \{ "keep" = 7 \} \}\]/);
  assert.match(stdout, /result = \{ "answer" = \["first"\], "nested" = \{  \} \}/);
  assert.match(stdout, /method = "_other"\nerror = \{ "code" = -32601, "message" = "other" \}/);
  assert.match(stdout, /method = "_unanswered"\nno_reply = true/);
  assert.doesNotMatch(stdout, /cwd|ignored|clientResponse|duplicate/);
  assert.match(stderr, /duplicate rule for "session\/prompt"/);
  assert.match(stderr, /dropped 4 null member\(s\)/);
  if (hasQmacp) {
    const script = join(dir, 'result.toml');
    writeFileSync(script, stdout);
    const { stdout: result } = run('qmacp', ['serve', '--script', script], { input: ndjson([request(1, 'initialize')]) });
    assert.equal(JSON.parse(result).result.protocolVersion, 1);
  }
});

test('rerecording in the same directory replays only the latest answer', { skip: !hasQmacp && 'qmacp is not on PATH' }, t => {
  const dir = scratch(t);
  const mock = join(dir, 'mock.toml');
  const wrapper = join(dir, 'proxy.sh');
  writeFileSync(wrapper, `#!/usr/bin/env bash\nexec qmacp --no-config --trace "$TAPE" --spawn "qmacp serve --script '$MOCK'" proxy\n`, { mode: 0o700 });
  const body = `
    set -euo pipefail
    source "$1"
    init_demo 04-wireshark
    export TAPE="$RUN_OUT/tape.ndjson"
    qmacp --no-config --spawn "'$PROXY_SCRIPT'" prompt --new --cwd "$LAB" --timeout 5 'Read it' > "$RUN_OUT/live.ndjson"
    node "$CONVERTER" "$TAPE" > "$RUN_OUT/tape.toml"
    qmacp --no-config --spawn "qmacp serve --script '$RUN_OUT/tape.toml'" prompt --new --cwd "$LAB" --timeout 5 'Read it' > "$RUN_OUT/replay.ndjson"
    jq -r 'select(.type == "done" and .ok).text' "$RUN_OUT/live.ndjson" "$RUN_OUT/replay.ndjson"
  `;
  for (const answer of ['first answer', 'second answer']) {
    writeFileSync(mock, `version = 1\n[[rule]]\nmethod = "session/new"\nresult = {sessionId = "s1"}\n[[rule]]\nmethod = "session/prompt"\nraw = [${JSON.stringify(JSON.stringify(chunk(answer)))}]\nresult = {stopReason = "end_turn"}\n`);
    const { stdout } = run('bash', ['-c', body, 'test', lib], {
      env: { ...process.env, QMACP_BIN: run('sh', ['-c', 'command -v qmacp']).stdout.trim(), QMACP_DEMO_OUT: dir,
        QMACP_DEMO_LAB: '', MOCK: mock, PROXY_SCRIPT: wrapper, CONVERTER: converter },
    });
    assert.deepEqual(stdout.trim().split('\n'), [answer, answer, 'PASS']);
  }
});
