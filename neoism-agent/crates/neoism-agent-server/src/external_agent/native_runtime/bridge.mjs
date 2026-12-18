// Scoped Neoism session messaging for native providers. Exposes ONLY the
// send/list/read actions of the Rust `session_message` tool (never configure,
// never arbitrary Neoism tools). Every call is routed through the single active
// Rust-owned turn as a `session.message` reverse request; Rust re-validates,
// applies current inherited permissions and the turn's cancellation.
import { createServer } from 'node:http';
import { randomBytes, timingSafeEqual } from 'node:crypto';

export const TOOL_NAME = 'session_message';
export const SERVER_NAME = 'neoism';
export const MAX_MESSAGE_BYTES = 4000;
export const MAX_IDEMPOTENCY_BYTES = 128;
// Backend inbox reads budget ~24 KB of rows (~30 KB serialized); never cut JSON there.
export const MAX_RESULT_BYTES = 64 * 1024;
const MAX_BODY_BYTES = 64 * 1024;
const MAX_ID_CHARS = 256;
const MAX_IN_FLIGHT = 4;
const PROTOCOL_VERSIONS = ['2025-06-18', '2025-03-26', '2024-11-05'];

export const TOOL_DESCRIPTION = 'Exchange short messages with related Neoism sessions. ' +
  'action "send": deliver `message` (max 4000 bytes) to `target` session ID (defaults to your parent); `wake` true starts the recipient\'s turn; ' +
  'reuse an `idempotency_key` when retrying the same send. ' +
  'Child-to-parent/ancestor sends are temporarily disabled, even when requested. Do not ask for approval, send progress, retry, or wait for parent replies through this channel. ' +
  'Continue within your assigned scope; report results and unresolved blockers in final task output. ' +
  'Any chat may contact unrelated conversations across directories. Reply to sender_session_id with send. Parents may send instructions to children without request_reply. Use an explicit target. ' +
  'action "read": check your inbox for messages sent to you; pass the last seen message_id as `after` to get only newer ones. ' +
  'Read at relevant checkpoints (before starting a major step, before finishing, or when told a reply is coming) rather than polling repeatedly. ' +
  'action "list": sessions you can message. Messaging may be disabled by the user.';
export const TOOL_SCHEMA = Object.freeze({
  type: 'object',
  properties: {
    action: { type: 'string', enum: ['send', 'read', 'list'] },
    target: { type: 'string', maxLength: MAX_ID_CHARS, description: 'send: recipient session ID; defaults to the parent session' },
    message: { type: 'string', description: 'send: message text, at most 4000 UTF-8 bytes' },
    wake: { type: 'boolean', description: 'send: wake the recipient (default false)' },
    request_reply: { type: 'boolean', description: 'Ask another conversation for a reply. Does not wake it. Omit for your children.' },
    idempotency_key: { type: 'string', description: 'send: optional 1-128 byte key; repeat it when retrying the same message' },
    after: { type: 'string', maxLength: MAX_ID_CHARS, description: 'read: only messages after this message_id' },
    limit: { type: 'integer', minimum: 1, maximum: 50, description: 'read/list: maximum rows' },
  },
  required: ['action'],
  additionalProperties: false,
});

// Codex validates dynamic tool schemas against a JSON-Schema subset; bounds are
// enforced by sanitizeInput (and again in Rust) rather than advertised.
export const BASIC_TOOL_SCHEMA = Object.freeze({
  type: 'object',
  properties: Object.fromEntries(Object.entries(TOOL_SCHEMA.properties).map(([key, { type, enum: values, description }]) =>
    [key, { type: type === 'integer' ? 'number' : type, ...(values ? { enum: values } : {}), ...(description ? { description } : {}) }])),
  required: ['action'],
  additionalProperties: false,
});

const fail = (message, code = -32602) => Object.assign(new Error(message), { code });
const plain = value => value !== null && typeof value === 'object' && !Array.isArray(value);
const bytes = text => Buffer.byteLength(text, 'utf8');
const FIELDS = { send: ['action', 'target', 'message', 'wake', 'request_reply', 'idempotency_key'], read: ['action', 'after', 'limit'], list: ['action', 'limit'] };
const present = value => value !== undefined && value !== null;

function identifier(value, name) {
  if (typeof value !== 'string' || !value.trim() || value.length > MAX_ID_CHARS) throw fail(`session_message ${name} must be a message or session ID`);
  return value;
}

/** Returns a fresh object containing only bridge-allowed fields. Throws on anything else. */
export function sanitizeInput(input) {
  if (!plain(input)) throw fail('session_message input must be an object');
  if (input.action === 'configure') throw fail('session_message configure is user-only and unavailable to external agents');
  const allowed = Object.hasOwn(FIELDS, input.action) ? FIELDS[input.action] : undefined;
  if (!allowed) throw fail('session_message action must be "send", "read" or "list"');
  for (const key of Object.keys(input)) if (!allowed.includes(key)) throw fail(`Unsupported session_message field for ${input.action}: ${key}`);
  const output = { action: input.action };
  if (input.action !== 'send') {
    if (present(input.limit)) {
      if (!Number.isSafeInteger(input.limit) || input.limit < 1 || input.limit > 50) throw fail('session_message limit must be an integer from 1 to 50');
      output.limit = input.limit;
    }
    if (present(input.after)) output.after = identifier(input.after, 'after');
    return output;
  }
  if (typeof input.message !== 'string' || !input.message.trim()) throw fail('session_message send requires a nonempty message');
  if (bytes(input.message) > MAX_MESSAGE_BYTES) throw fail(`session_message message exceeds ${MAX_MESSAGE_BYTES} UTF-8 bytes`);
  output.message = input.message;
  if (present(input.target)) output.target = identifier(input.target, 'target');
  if (present(input.wake)) {
    if (typeof input.wake !== 'boolean') throw fail('session_message wake must be a boolean');
    output.wake = input.wake;
  }
  if (present(input.request_reply)) {
    if (typeof input.request_reply !== 'boolean') throw fail('session_message request_reply must be a boolean');
    output.request_reply = input.request_reply;
  }
  if (present(input.idempotency_key)) {
    const key = input.idempotency_key;
    if (typeof key !== 'string' || !key || bytes(key) > MAX_IDEMPOTENCY_BYTES) throw fail(`session_message idempotency_key must be 1-${MAX_IDEMPOTENCY_BYTES} UTF-8 bytes`);
    output.idempotency_key = key;
  }
  return output;
}

/** Byte-bounded on a UTF-8 boundary; normal results (incl. full inbox JSON) fit. */
export function boundedText(text, limit = MAX_RESULT_BYTES) {
  const value = typeof text === 'string' ? text : JSON.stringify(text ?? null);
  if (bytes(value) <= limit) return value;
  const cut = Buffer.from(value, 'utf8').subarray(0, limit).toString('utf8').replace(/\uFFFD+$/, '');
  return `${cut}\n[session_message result truncated]`;
}

/** Rust replies with a ToolExecutionResult-like { title, output }. */
export function resultText(result) {
  return boundedText(plain(result) && typeof result.output === 'string' ? result.output : result);
}

/**
 * Turn-bound router. `bind(request)` attaches the active turn's reverse-request
 * function and returns a release callback; release rejects in-flight calls.
 * Calls with zero or several bound turns are refused rather than guessed.
 */
export function createRouter() {
  const bindings = new Set();
  let closed = false;
  return {
    bind(request) {
      if (closed) throw new Error('session messaging bridge is closed');
      let rejectEnded;
      const ended = new Promise((_, reject) => { rejectEnded = reject; });
      ended.catch(() => {});
      const binding = { request, ended, rejectEnded, inFlight: 0 };
      bindings.add(binding);
      let released = false;
      return () => {
        if (released) return;
        released = true;
        bindings.delete(binding);
        rejectEnded(fail('Neoism turn ended before session_message completed', -32001));
      };
    },
    async call(input) {
      const args = sanitizeInput(input);
      if (closed) throw fail('session messaging bridge is closed', -32001);
      if (bindings.size !== 1) throw fail(bindings.size ? 'session_message is ambiguous across active turns' : 'session_message requires an active Neoism turn', -32001);
      const [binding] = bindings;
      if (binding.inFlight >= MAX_IN_FLIGHT) throw fail('too many concurrent session_message calls', -32001);
      binding.inFlight++;
      try { return await Promise.race([binding.request('session.message', { input: args }), binding.ended]); }
      finally { binding.inFlight--; }
    },
    close() {
      closed = true;
      for (const binding of bindings) binding.rejectEnded(fail('session messaging bridge is closed', -32001));
      bindings.clear();
    },
    get active() { return bindings.size; },
  };
}

function rpcResult(id, result) { return { jsonrpc: '2.0', id, result }; }
function rpcError(id, code, message) { return { jsonrpc: '2.0', id: id ?? null, error: { code, message } }; }

async function handleRpc(router, message) {
  const { id, method, params } = message;
  const isRequest = Object.hasOwn(message, 'id');
  if (!isRequest) return undefined; // notifications/initialized, cancellations: acknowledged with 202
  switch (method) {
    case 'initialize': {
      const requested = params?.protocolVersion;
      return rpcResult(id, { protocolVersion: PROTOCOL_VERSIONS.includes(requested) ? requested : PROTOCOL_VERSIONS[0],
        capabilities: { tools: { listChanged: false } }, serverInfo: { name: SERVER_NAME, version: '1.0.0' } });
    }
    case 'ping': return rpcResult(id, {});
    case 'tools/list': return rpcResult(id, { tools: [{ name: TOOL_NAME, description: TOOL_DESCRIPTION, inputSchema: TOOL_SCHEMA }] });
    case 'tools/call': {
      if (params?.name !== TOOL_NAME) return rpcError(id, -32602, `Unknown tool: ${String(params?.name).slice(0, 64)}`);
      try {
        const result = await router.call(params.arguments ?? {});
        return rpcResult(id, { content: [{ type: 'text', text: resultText(result) }], isError: false });
      } catch (error) {
        // Tool-level failures are model-visible results, not transport errors.
        return rpcResult(id, { content: [{ type: 'text', text: boundedText(error.message ?? String(error), 2000) }], isError: true });
      }
    }
    default: return rpcError(id, -32601, 'Method not found');
  }
}

/**
 * Minimal Streamable-HTTP MCP endpoint on 127.0.0.1 with a per-process random
 * bearer token. Stateless JSON responses only; no SSE stream is offered.
 */
export async function listenMcp(router) {
  const token = randomBytes(32).toString('hex');
  const expected = Buffer.from(`Bearer ${token}`);
  const sockets = new Set();
  let port;
  const server = createServer((req, res) => {
    const reply = (status, body, headers = {}) => {
      res.writeHead(status, { 'Cache-Control': 'no-store', ...(body === undefined ? {} : { 'Content-Type': 'application/json' }), ...headers });
      res.end(body === undefined ? undefined : JSON.stringify(body));
    };
    const supplied = Buffer.from(String(req.headers.authorization ?? ''));
    if (supplied.length !== expected.length || !timingSafeEqual(supplied, expected)) { req.resume(); return reply(401, rpcError(null, -32001, 'Unauthorized')); }
    // DNS-rebinding and browser defenses: loopback Host only, no browser Origin.
    if (![`127.0.0.1:${port}`, `localhost:${port}`].includes(req.headers.host) || req.headers.origin !== undefined) { req.resume(); return reply(403, rpcError(null, -32001, 'Forbidden')); }
    if (new URL(req.url, 'http://127.0.0.1').pathname !== '/mcp') { req.resume(); return reply(404, rpcError(null, -32601, 'Not found')); }
    if (req.method !== 'POST') { req.resume(); return reply(405, undefined, { Allow: 'POST' }); }
    if (!String(req.headers['content-type'] ?? '').toLowerCase().startsWith('application/json')) { req.resume(); return reply(415, rpcError(null, -32700, 'Expected application/json')); }
    const chunks = []; let size = 0, aborted = false;
    req.on('data', chunk => {
      if (aborted) return;
      size += chunk.length;
      if (size > MAX_BODY_BYTES) { aborted = true; reply(413, rpcError(null, -32600, 'Request too large')); req.destroy(); return; }
      chunks.push(chunk);
    });
    req.on('end', async () => {
      if (aborted) return;
      let message;
      try { message = JSON.parse(Buffer.concat(chunks).toString('utf8')); } catch { return reply(400, rpcError(null, -32700, 'Parse error')); }
      if (!plain(message) || message.jsonrpc !== '2.0') return reply(400, rpcError(null, -32600, 'Invalid JSON-RPC request (batches are unsupported)'));
      if (!Object.hasOwn(message, 'method')) return reply(202);
      if (typeof message.method !== 'string') return reply(400, rpcError(message.id, -32600, 'Invalid JSON-RPC request'));
      const response = await handleRpc(router, message);
      if (response === undefined) return reply(202);
      if (!res.destroyed) reply(200, response);
    });
  });
  server.on('connection', socket => { sockets.add(socket); socket.once('close', () => sockets.delete(socket)); });
  server.headersTimeout = 10000;
  server.requestTimeout = 0; // tool calls may wait on human-facing Rust work; turn release bounds them
  await new Promise((resolve, reject) => { server.once('error', reject); server.listen(0, '127.0.0.1', () => { server.off('error', reject); resolve(); }); });
  port = server.address().port;
  let closing;
  return {
    url: `http://127.0.0.1:${port}/mcp`,
    headers: { Authorization: `Bearer ${token}` },
    close() {
      closing ??= new Promise(resolve => {
        server.close(() => resolve());
        for (const socket of sockets) socket.destroy();
      });
      return closing;
    },
  };
}

/** Host-owned bridge: router + loopback MCP endpoint, closed with the runtime. */
export async function createMessagingBridge() {
  const router = createRouter();
  let endpoint;
  try { endpoint = await listenMcp(router); }
  catch (error) { router.close(); throw error; }
  let closing;
  return {
    bind: request => router.bind(request),
    call: input => router.call(input),
    // Adapters receive only this descriptor, never the router.
    descriptor: Object.freeze({ serverName: SERVER_NAME, toolName: TOOL_NAME, url: endpoint.url,
      headers: Object.freeze({ ...endpoint.headers }), description: TOOL_DESCRIPTION, inputSchema: TOOL_SCHEMA }),
    close() { closing ??= (async () => { router.close(); await endpoint.close(); })(); return closing; },
  };
}
