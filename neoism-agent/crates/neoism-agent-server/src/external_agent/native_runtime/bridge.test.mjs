import test from 'node:test';
import assert from 'node:assert/strict';
import { request as httpRequest } from 'node:http';
import { createMessagingBridge } from './bridge.mjs';

function deferred() {
  let resolve, reject;
  const promise = new Promise((a, b) => { resolve = a; reject = b; });
  return { promise, resolve, reject };
}
// Raw HTTP so tests control Host/Origin headers exactly.
function post(url, body, headers = {}) {
  const target = new URL(url);
  return new Promise((resolve, reject) => {
    const payload = typeof body === 'string' ? body : JSON.stringify(body);
    const req = httpRequest({ host: target.hostname, port: target.port, path: target.pathname, method: headers.method ?? 'POST',
      headers: { 'Content-Type': 'application/json', Host: target.host, ...headers } }, res => {
      let text = '';
      res.on('data', chunk => { text += chunk; });
      res.on('end', () => resolve({ status: res.statusCode, body: text ? JSON.parse(text) : undefined }));
    });
    req.on('error', reject);
    req.end(payload);
  });
}
const rpc = (method, params, id = 1) => ({ jsonrpc: '2.0', id, method, params });
const call = (args, id) => rpc('tools/call', { name: 'session_message', arguments: args }, id);

test('bridge endpoint requires the bearer token, loopback Host, no Origin, bounded bodies', async t => {
  const bridge = await createMessagingBridge();
  t.after(() => bridge.close());
  const { url, headers } = bridge.descriptor;
  assert.match(url, /^http:\/\/127\.0\.0\.1:\d+\/mcp$/);
  assert.equal((await post(url, rpc('tools/list'))).status, 401);
  assert.equal((await post(url, rpc('tools/list'), { Authorization: 'Bearer wrong' })).status, 401);
  assert.equal((await post(url, rpc('tools/list'), { Authorization: headers.Authorization + 'x' })).status, 401);
  assert.equal((await post(url, rpc('tools/list'), { ...headers, Host: 'attacker.example' })).status, 403);
  assert.equal((await post(url, rpc('tools/list'), { ...headers, Origin: 'https://attacker.example' })).status, 403);
  assert.equal((await post(url.replace('/mcp', '/other'), rpc('tools/list'), headers)).status, 404);
  assert.equal((await post(url, '', { ...headers, method: 'GET' })).status, 405);
  assert.equal((await post(url, { jsonrpc: '2.0', id: 1, method: 'ping', params: { pad: 'x'.repeat(70 * 1024) } }, headers)).status, 413);
  assert.equal((await post(url, [rpc('ping')], headers)).status, 400);
  const listed = await post(url, rpc('tools/list'), headers);
  assert.equal(listed.status, 200);
  assert.deepEqual(listed.body.result.tools.map(tool => tool.name), ['session_message']);
  assert.deepEqual(listed.body.result.tools[0].inputSchema.properties.action.enum, ['send', 'read', 'list']);
  assert.match(listed.body.result.tools[0].description, /checkpoints/);
  const unknown = await post(url, rpc('tools/call', { name: 'bash', arguments: { command: 'id' } }), headers);
  assert.equal(unknown.body.error.code, -32602);
});

test('calls route only through the single bound turn; configure and extra fields never reach Rust', async t => {
  const bridge = await createMessagingBridge();
  t.after(() => bridge.close());
  const { url, headers } = bridge.descriptor;
  const unbound = await post(url, call({ action: 'list' }), headers);
  assert.equal(unbound.body.result.isError, true);
  assert.match(unbound.body.result.content[0].text, /active Neoism turn/);

  const seen = [];
  // A full backend inbox read (~30 KB of JSON) must come back intact.
  const inbox = JSON.stringify({ messages: Array.from({ length: 30 }, (_, i) => ({ message_id: `m${i}`, content: 'é'.repeat(500) })), has_more: false });
  const release = bridge.bind(async (method, params) => { seen.push([method, params]); return { title: 'Agent inbox', output: params.input.action === 'read' ? inbox : 'delivered' }; });
  const sent = await post(url, call({ action: 'send', message: 'é'.repeat(2000), request_reply: true, idempotency_key: 'question-1' }), headers);
  assert.deepEqual(sent.body.result, { content: [{ type: 'text', text: 'delivered' }], isError: false });
  const read = await post(url, call({ action: 'read', after: 'm0', limit: 30 }), headers);
  assert.equal(read.body.result.content[0].text, inbox);
  for (const args of [{ action: 'configure', enabled: true }, { action: 'send', message: 'x', enabled: true }, { action: 'list', target: 'p' },
    { action: 'list', after: 'm' }, { action: 'read', message: 'x' }, { action: 'send', message: 'é'.repeat(2001) },
    { action: 'send', message: 'x', idempotency_key: 'k'.repeat(129) }, { action: 'read', limit: 51 },
    { action: 'send', message: 'x', request_reply: 'yes' }, { action: 'read', request_reply: true }]) {
    const refused = await post(url, call(args), headers);
    assert.equal(refused.body.result.isError, true, JSON.stringify(args));
  }
  assert.deepEqual(seen, [['session.message', { input: { action: 'send', message: 'é'.repeat(2000), request_reply: true, idempotency_key: 'question-1' } }],
    ['session.message', { input: { action: 'read', after: 'm0', limit: 30 } }]]);

  const second = bridge.bind(async () => ({ output: 'wrong turn' }));
  assert.match((await post(url, call({ action: 'list' }), headers)).body.result.content[0].text, /ambiguous/);
  second();
  release();
  assert.match((await post(url, call({ action: 'list' }), headers)).body.result.content[0].text, /active Neoism turn/);
  assert.equal(seen.length, 2);
});

test('turn release fails in-flight calls; close stops the listener and refuses new bindings', async t => {
  const bridge = await createMessagingBridge();
  t.after(() => bridge.close());
  const { url, headers } = bridge.descriptor;
  const pending = deferred(), entered = deferred();
  const release = bridge.bind(() => { entered.resolve(); return pending.promise; });
  const inFlight = post(url, call({ action: 'list' }), headers);
  await entered.promise;
  release();
  const result = await inFlight;
  assert.equal(result.body.result.isError, true);
  assert.match(result.body.result.content[0].text, /turn ended/);
  pending.resolve({ output: 'late' });

  const stuck = deferred();
  bridge.bind(() => stuck.promise);
  const orphan = bridge.call({ action: 'list' });
  await bridge.close();
  await assert.rejects(orphan, /closed/);
  assert.throws(() => bridge.bind(async () => ({})), /closed/);
  await assert.rejects(post(url, rpc('ping'), headers), /ECONNREFUSED/);
});
