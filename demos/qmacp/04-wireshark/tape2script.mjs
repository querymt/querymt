#!/usr/bin/env node
import { createReadStream } from 'node:fs';
import { createInterface } from 'node:readline';

const own = (value, key) => Object.hasOwn(value ?? {}, key);
const quote = value => JSON.stringify(value).replaceAll('\x7f', '\\u007f');

function toml(value) {
  if (typeof value === 'string') return quote(value);
  if (typeof value === 'boolean' || Number.isFinite(value)) return String(value);
  if (Array.isArray(value)) return `[${value.map(toml).join(', ')}]`;
  if (value !== null && typeof value === 'object') {
    return `{ ${Object.entries(value).map(([key, member]) => `${quote(key)} = ${toml(member)}`).join(', ')} }`;
  }
  throw new Error('value cannot be represented in TOML');
}

async function convert(path, selected) {
  let connection = selected;
  const pending = new Map();
  const exchanges = [];
  const lines = createInterface({ input: createReadStream(path), crlfDelay: Infinity });
  for await (const line of lines) {
    if (!line.trim()) continue;
    const { conn, n, dir, frame } = JSON.parse(line);
    if (conn !== 'agent' || !frame || typeof frame !== 'object') continue;
    if (connection === undefined && dir === 'out' && frame.method === 'initialize') connection = n ?? null;
    if (connection === undefined || connection !== (n ?? null)) continue;
    const hasMethod = typeof frame.method === 'string';
    const hasId = own(frame, 'id');
    if (dir === 'out' && hasMethod && hasId) {
      if (pending.has(frame.id)) throw new Error('overlapping outbound requests have the same id');
      const exchange = { frame, raw: [], requests: [] };
      exchanges.push(exchange);
      pending.set(frame.id, exchange);
    } else if (dir === 'in' && !hasMethod && hasId) {
      const exchange = pending.get(frame.id);
      if (exchange) {
        exchange.response = frame;
        pending.delete(frame.id);
      }
    } else if (dir === 'in' && hasMethod) {
      for (const exchange of pending.values()) {
        if (hasId) exchange.requests.push({ method: frame.method, ...(own(frame, 'params') && { params: frame.params }) });
        else exchange.raw.push(JSON.stringify(frame));
      }
    }
  }

  let dropped = 0;
  function prune(value) {
    const keep = member => {
      if (member !== null) return true;
      dropped++;
      return false;
    };
    if (Array.isArray(value)) return value.filter(keep).map(prune);
    if (value !== null && typeof value === 'object') {
      return Object.fromEntries(Object.entries(value).filter(([, member]) => keep(member)).map(([key, member]) => [key, prune(member)]));
    }
    return value;
  }

  const initialization = exchanges.find(({ frame }) => frame.method === 'initialize')?.response?.result;
  if (!initialization || typeof initialization !== 'object' || Array.isArray(initialization)) {
    throw new Error('selected agent connection has no successful initialize exchange');
  }
  const output = ['version = 1', '', '[initialize]'];
  for (const [key, value] of Object.entries(prune(initialization))) output.push(`${quote(key)} = ${toml(value)}`);
  const seen = new Set();
  for (const { frame, response, raw, requests } of exchanges) {
    if (frame.method === 'initialize') continue;
    const match = {};
    if (frame.params?.sessionId != null) match['/sessionId'] = frame.params.sessionId;
    if (frame.params?.prompt?.[0]?.text != null) match['/prompt/0/text'] = frame.params.prompt[0].text;
    const key = JSON.stringify([frame.method, match]);
    if (seen.has(key)) {
      console.error(`warning: duplicate rule for ${quote(frame.method)}; keeping the first`);
      continue;
    }
    seen.add(key);
    output.push('', '[[rule]]', `method = ${toml(frame.method)}`);
    if (Object.keys(match).length) output.push(`match = ${toml(match)}`);
    if (raw.length) output.push(`raw = ${toml(raw)}`);
    if (requests.length) output.push(`requests = ${toml(prune(requests))}`);
    if (!response) output.push('no_reply = true');
    else if (own(response, 'error')) output.push(`error = ${toml(prune(response.error))}`);
    else output.push(`result = ${toml(prune(response.result))}`);
  }
  console.error(`dropped ${dropped} null member(s)`);
  return `${output.join('\n')}\n`;
}

try {
  const [path, flag, number, ...rest] = process.argv.slice(2);
  if (!path || (flag !== undefined && (flag !== '--conn' || !/^\d+$/.test(number ?? '') || !Number.isSafeInteger(Number(number)) || rest.length))) {
    throw new Error('usage: tape2script.mjs TAPE [--conn N]');
  }
  process.stdout.write(await convert(path, flag === undefined ? undefined : Number(number)));
} catch (error) {
  console.error(`tape2script: ${error.message}`);
  process.exitCode = 1;
}
