// Run with Node 22+ and Chromium after web/build.sh (see knowledge/development.md).
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { createHash, randomUUID } from 'node:crypto';
import { once } from 'node:events';
import { createReadStream, statSync } from 'node:fs';
import { mkdtemp, rm } from 'node:fs/promises';
import { createServer } from 'node:http';
import { networkInterfaces, tmpdir } from 'node:os';
import { join } from 'node:path';
import { setTimeout as sleep } from 'node:timers/promises';
import { fileURLToPath } from 'node:url';

const dist = process.argv[2] ?? fileURLToPath(new URL('../dist/', import.meta.url));
const session = 'clipboard-fixture';
const transcript = 'Transcript clipboard sentinel Alpha Bravo Charlie';
const assets = new Map([
  ['/querymt_gpui.js', 'text/javascript'],
  ['/querymt_gpui_bg.wasm', 'application/wasm'],
  ['/index.html', 'text/html'],
]);
for (const path of assets.keys()) statSync(join(dist, path));
const lan = Object.values(networkInterfaces()).flat().find(addr => addr.family === 'IPv4' && !addr.internal)?.address;
const allowed = addr => addr === '127.0.0.1' || addr === lan;
const server = createServer((req, res) => {
  if (!allowed(req.socket.remoteAddress)) return res.writeHead(403).end();
  if (req.url === '/fixture') return res.writeHead(200, { 'Content-Type': 'text/html' }).end('<textarea></textarea>');
  const pathname = req.url.split('?', 1)[0];
  const path = pathname.startsWith('/sessions/') || pathname === '/settings' ? '/index.html' : pathname;
  if (!assets.has(path)) return res.writeHead(404).end();
  const file = join(dist, path);
  res.writeHead(200, { 'Content-Type': assets.get(path), 'Content-Length': statSync(file).size });
  createReadStream(file).pipe(res);
});

// A small, text-only ACP fixture; no real agent, database, or API credentials.
const agents = new Set();
let loaded = 0;
let authResponses = 0;
server.on('upgrade', (req, socket) => {
  if (req.url !== '/acp/ws' || !allowed(socket.remoteAddress)) return socket.destroy();
  const accept = createHash('sha1').update(req.headers['sec-websocket-key'] + '258EAFA5-E914-47DA-95CA-C5AB0DC85B11').digest('base64');
  socket.write(`HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Accept: ${accept}\r\n\r\n`);
  agents.add(socket);
  socket.on('close', () => agents.delete(socket));
  socket.on('error', () => socket.destroy());
  const send = msg => {
    const body = Buffer.from(JSON.stringify({ jsonrpc: '2.0', ...msg }));
    const header = body.length < 126 ? [0x81, body.length] : [0x81, 126, body.length >> 8, body.length & 255];
    socket.write(Buffer.concat([Buffer.from(header), body]));
  };
  let buffer = Buffer.alloc(0);
  socket.on('data', chunk => {
    buffer = Buffer.concat([buffer, chunk]);
    while (buffer.length >= 2) {
      if ((buffer[0] & 15) === 8) return socket.end();
      if (buffer[0] !== 0x81 || !(buffer[1] & 128)) return socket.destroy();
      const short = buffer[1] & 127;
      if (short === 127) return socket.destroy();
      const offset = short === 126 ? 4 : 2;
      if (buffer.length < offset) return;
      const length = short === 126 ? buffer.readUInt16BE(2) : short;
      if (buffer.length < offset + 4 + length) return;
      const mask = buffer.subarray(offset, offset + 4);
      const text = buffer.subarray(offset + 4, offset + 4 + length).map((b, i) => b ^ mask[i % 4]).toString();
      buffer = buffer.subarray(offset + 4 + length);
      for (const row of text.trim().split('\n')) {
        const { id, method } = JSON.parse(row);
        if (id === undefined) continue;
        let result = {};
        if (method === 'initialize') result = { protocolVersion: 1, agentCapabilities: { loadSession: true, sessionCapabilities: { list: {} } } };
        if (method === '_querymt/capabilities') result = { methods: ['querymt/auth/setApiToken'] };
        if (method === '_querymt/auth/status') {
          result = { providers: [{ provider: 'openai', display_name: 'OpenAI', env_var_name: 'OPENAI_API_KEY' }] };
          authResponses++;
        }
        if (method === 'session/list') result = { sessions: [{ sessionId: session, cwd: '/fixture', title: 'Clipboard fixture' }] };
        if (method === 'session/load') {
          send({ method: 'session/update', params: { sessionId: session, update: {
            sessionUpdate: 'agent_message_chunk', messageId: 'fixture', content: { type: 'text', text: transcript },
          } } });
          loaded++;
        }
        send({ id, result });
      }
    }
  });
});

async function until(label, fn) {
  const end = Date.now() + 15_000;
  for (;;) {
    const value = await fn();
    if (value) return value;
    if (Date.now() >= end) throw new Error(`Timed out: ${label}`);
    await sleep(50);
  }
}

await new Promise(resolve => server.listen(0, lan ? '0.0.0.0' : '127.0.0.1', resolve));
const port = server.address().port;
const loop = `http://127.0.0.1:${port}`;
const profile = await mkdtemp(join(tmpdir(), 'qmt-clipboard-'));
const chrome = spawn(process.env.CHROMIUM || 'chromium', [
  '--headless=new', '--ozone-platform=headless', '--no-proxy-server', '--no-first-run',
  '--disable-background-networking', '--remote-debugging-port=0', '--force-device-scale-factor=1',
  '--window-size=1280,800', '--use-angle=swiftshader', '--enable-unsafe-swiftshader',
  `--user-data-dir=${profile}`, 'about:blank',
]);
let socket;
try {
  let stderr = '';
  chrome.stderr.on('data', data => { stderr += data; });
  const url = await Promise.race([
    until('Chromium CDP address', () => stderr.match(/DevTools listening on (ws:\/\/\S+)/)?.[1]),
    once(chrome, 'exit').then(([code]) => { throw new Error(`Chromium exited (${code}): ${stderr}`); }),
  ]);
  socket = new WebSocket(url);
  await once(socket, 'open');
  let next = 0;
  const calls = new Map();
  const errors = [];
  socket.addEventListener('message', ({ data }) => {
    const msg = JSON.parse(data);
    if (msg.id !== undefined) {
      calls.get(msg.id)?.(msg);
      calls.delete(msg.id);
    }
    if (msg.method === 'Runtime.exceptionThrown') errors.push(msg.params.exceptionDetails.exception?.description ?? msg.params.exceptionDetails.text);
  });
  let tab;
  function cdp(method, params = {}, sessionId = tab) {
    return new Promise((resolve, reject) => {
      const id = ++next;
      const timer = setTimeout(() => { calls.delete(id); reject(new Error(`CDP timeout: ${method}`)); }, 15_000);
      calls.set(id, msg => {
        clearTimeout(timer);
        if (msg.error) reject(new Error(`${method}: ${msg.error.message}`));
        else resolve(msg.result);
      });
      socket.send(JSON.stringify({ id, method, params, sessionId: sessionId ?? undefined }));
    });
  }
  async function js(expression) {
    const { result, exceptionDetails } = await cdp('Runtime.evaluate', { expression, returnByValue: true, awaitPromise: true });
    if (exceptionDetails) throw new Error(exceptionDetails.exception?.description ?? exceptionDetails.text);
    return result.value;
  }
  async function open(url) {
    await cdp('Page.navigate', { url });
    await until(url, () => js(`location.href === ${JSON.stringify(url)} && document.readyState === 'complete'`));
  }
  const { targetId } = (await cdp('Target.getTargets')).targetInfos.find(t => t.type === 'page');
  const app = (await cdp('Target.attachToTarget', { targetId, flatten: true })).sessionId;
  const probe = (await cdp('Target.attachToTarget', {
    targetId: (await cdp('Target.createTarget', { url: `${loop}/fixture`, background: true })).targetId,
    flatten: true,
  })).sessionId;
  tab = app;
  await cdp('Page.enable');
  await cdp('Runtime.enable');
  await cdp('Page.addScriptToEvaluateOnNewDocument', { source: `
    window.nativeEvents = [];
    for (const type of ['copy', 'paste']) window.addEventListener(type, event => {
      if (event.isTrusted && event.target instanceof HTMLTextAreaElement) nativeEvents.push(type);
    }, true);
  ` });

  const mac = process.platform === 'darwin';
  async function key(key, code, windowsVirtualKeyCode, modifiers) {
    const params = { key, code, windowsVirtualKeyCode, modifiers };
    await cdp('Input.dispatchKeyEvent', { type: 'rawKeyDown', ...params });
    await cdp('Input.dispatchKeyEvent', { type: 'keyUp', ...params });
  }
  const letter = ch => key(ch, `Key${ch.toUpperCase()}`, ch.toUpperCase().charCodeAt(0), mac ? 4 : 2);
  async function clipboard(seed) {
    tab = probe;
    try {
      await cdp('Page.bringToFront');
      await until('native textarea', () => js('Boolean(document.querySelector("textarea"))'));
      await js(`{
        const t = document.querySelector('textarea');
        t.value = ${JSON.stringify(seed ?? '')};
        t.focus();
        t.select();
      }`);
      await letter(seed ? 'c' : 'v');
      return await js('document.querySelector("textarea").value');
    } finally {
      tab = app;
      await cdp('Page.bringToFront');
    }
  }
  const mouse = (type, x, y, extra = {}) => cdp('Input.dispatchMouseEvent', { type, x, y, ...extra });
  async function select(x, y, end = x) {
    await mouse('mouseMoved', x, y);
    await mouse('mousePressed', x, y, { button: 'left', clickCount: 1 });
    if (end !== x) await mouse('mouseMoved', end, y, { button: 'left', buttons: 1 });
    await mouse('mouseReleased', end, y, { button: 'left', clickCount: 1 });
  }
  const editor = () => js(`(() => {
    const t = document.querySelector('textarea');
    return { value: t.value, focused: t === document.activeElement, selected: t.value.slice(t.selectionStart, t.selectionEnd) };
  })()`);
  const origins = [[loop, true], ...(lan ? [[`http://${lan}:${port}`, false]] : [])];
  for (const [origin, secure] of origins) {
    if (secure) await cdp('Browser.setPermission', { origin, permission: { name: 'clipboard-read' }, setting: 'denied' }, null);
    await open(`${origin}/fixture`);
    assert.equal(await js('isSecureContext'), secure);
    assert.equal(await js(secure ? `navigator.permissions.query({name:'clipboard-read'}).then(p => p.state)` : 'typeof navigator.clipboard'), secure ? 'denied' : 'undefined');
    await js(`localStorage.setItem('querymt-gpui:state', JSON.stringify({ configs: [] }))`);
    const previousLoad = loaded;
    await open(`${origin}/sessions/${encodeURIComponent(`ws-${new URL(origin).host}`)}/${session}`);
    await until('GPUI session and transcript', async () => loaded > previousLoad && await js(`Boolean(document.querySelector('canvas') && !document.getElementById('loading'))`));

    const old = `old-${randomUUID()}`;
    await clipboard(old);
    assert.equal(await clipboard(), old, 'native clipboard fixture works');
    // Canvas has no DOM text nodes. The fixture has one transcript line near
    // the top, and a composer below it, at this fixed viewport/device scale.
    await select(354, 72, 685);
    await letter('c');
    assert.equal(await clipboard(), transcript, 'copy transcript selection, not the DOM mirror or previous clipboard');

    const pasted = `paste-${randomUUID()}`;
    await clipboard(pasted);
    assert.equal(await clipboard(), pasted, 'new native clipboard payload');
    const y = await js('innerHeight - 114');
    await select(480, y);
    await until('composer focus', () => js(`document.activeElement?.getAttribute('enterkeyhint') === 'enter' && !document.activeElement.readOnly`));
    await letter('v');
    assert.deepEqual(await js('nativeEvents'), ['copy', 'paste'], 'browser delivers native paste to GPUI');
    assert.equal((await editor()).focused, true, 'paste retains composer focus');
    // Type without clicking again. This also flushes the GPUI IME mirror.
    await cdp('Input.dispatchKeyEvent', { type: 'keyDown', key: 'z', code: 'KeyZ', windowsVirtualKeyCode: 90, text: 'z' });
    await cdp('Input.dispatchKeyEvent', { type: 'keyUp', key: 'z', code: 'KeyZ', windowsVirtualKeyCode: 90 });
    // The pinned GPUI web Input keymap uses Ctrl+A even on macOS.
    await key('a', 'KeyA', 65, 2);
    await until('composer selection', async () => (await editor()).selected.length > 0);
    assert.equal((await editor()).selected, `${pasted}z`, 'paste and subsequent typing appear in GPUI');
    await letter('c');
    assert.equal(await clipboard(), `${pasted}z`, 'copy replaces clipboard with the composer selection');
    assert.deepEqual(await js('nativeEvents'), ['copy', 'paste', 'copy']);
    assert.deepEqual(errors, [], 'no uncaught clipboard errors');
    console.log(`PASS ${secure ? 'secure loopback (Async Clipboard read denied)' : 'LAN HTTP'}: transcript copy, composer paste, typing and copy`);
  }
  if (!lan) console.log('SKIP LAN HTTP (no non-loopback IPv4 address)');

  const previousAuth = authResponses;
  await open(`${loop}/settings?section=providers`);
  await until('providers page', async () => authResponses > previousAuth && await js(`Boolean(document.querySelector('canvas') && !document.getElementById('loading'))`));
  const sentinel = `keep-${randomUUID()}`;
  await clipboard(sentinel);
  const frame = () => js('new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(() => resolve(true))))');
  await frame();
  await select(580, 256); // Expand OpenAI.
  await frame();
  await select(605, 478); // Set API key.
  await until('masked API key editor focus', () => js(`document.activeElement?.tagName === 'TEXTAREA' && !document.activeElement.readOnly`));
  await frame(); // Let GPUI paint the new input before IME text arrives.
  const dummy = 'clipboard-test-not-a-secret';
  await cdp('Input.insertText', { text: dummy });
  await key('a', 'KeyA', 65, 2);
  await until('masked selection', async () => (await editor()).selected.length === dummy.length);
  assert.notEqual((await editor()).selected, dummy);
  await letter('c');
  assert.equal(await clipboard(), sentinel, 'masked copy must not replace the clipboard');
  assert.deepEqual(await js('nativeEvents'), ['copy']);
  assert.deepEqual(errors, [], 'no uncaught clipboard errors');
  console.log('PASS masked API key: copy leaves the clipboard unchanged');
} finally {
  socket?.close();
  if (chrome.pid && chrome.exitCode === null && chrome.signalCode === null) {
    chrome.kill();
    await once(chrome, 'exit');
  }
  for (const agent of agents) agent.destroy();
  server.closeAllConnections();
  server.close();
  await rm(profile, { recursive: true, force: true, maxRetries: 5 });
}
