import test from 'node:test';
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { createHost } from './host.mjs';

test('CLI speaks only JSON on stdout and exits cleanly after runtime.close without any provider startup', async () => {
  const child = spawn(process.execPath, [fileURLToPath(new URL('./host.mjs', import.meta.url))], { stdio: ['pipe', 'pipe', 'pipe'] });
  let stdout = '', stderr = '';
  child.stdout.on('data', chunk => { stdout += chunk; }); child.stderr.on('data', chunk => { stderr += chunk; });
  const timer = setTimeout(() => child.kill('SIGKILL'), 5000);
  const exited = new Promise((resolve, reject) => { child.once('error', reject); child.once('close', resolve); });
  child.stdin.write('{bad}\n' + JSON.stringify({ jsonrpc: '2.0', id: 90, method: 'runtime.close' }) + '\n');
  const code = await exited; clearTimeout(timer);
  assert.equal(code, 0, stderr);
  const messages = stdout.trim().split('\n').map(line => JSON.parse(line));
  assert.equal(messages[0].error.code, -32700);
  assert.deepEqual(messages[1], { jsonrpc: '2.0', id: 90, result: { closed: true } });
  assert.equal(stderr, '');
});

test('real Claude adapter through the host publishes confirmed identity before content after a lazy open', async t => {
  const frames = [], nativeMessages = [], readers = [];
  let ended = false, wakeInput;
  const sdk = {
    query({ prompt }) {
      void (async () => {
        for await (const input of prompt) {
          wakeInput?.(input);
          const messages = [
            { type: 'system', subtype: 'init', model: 'claude-sonnet-4-6', session_id: 'native-session', parent_tool_use_id: null },
            { type: 'assistant', uuid: 'native-uuid', session_id: 'native-session', parent_tool_use_id: null,
              message: { id: 'native-message', content: [{ type: 'text', text: 'Actual SDK shape' }] } },
            { type: 'result', subtype: 'success', is_error: false, session_id: 'native-session', parent_tool_use_id: null,
              usage: { input_tokens: 3, output_tokens: 2 } },
          ];
          for (const message of messages) {
            if (readers.length) readers.shift()({ done: false, value: message });
            else nativeMessages.push(message);
          }
        }
      })();
      return {
        initializationResult: async () => ({ models: [{ value: 'default', displayName: 'Native default' }], commands: [], account: { tokenSource: 'none' } }),
        [Symbol.asyncIterator]() { return this; },
        next() {
          if (nativeMessages.length) return Promise.resolve({ done: false, value: nativeMessages.shift() });
          if (ended) return Promise.resolve({ done: true });
          return new Promise(resolve => readers.push(resolve));
        },
        close() { ended = true; for (const reader of readers.splice(0)) reader({ done: true }); },
      };
    },
  };
  const host = createHost({ output: frame => frames.push(frame), sdk }); t.after(() => host.close());
  const send = (id, method, params = {}) => host.receive({ jsonrpc: '2.0', id, method, params });
  await send(100, 'runtime.initialize', { provider: 'claude', cwd: '/project' });
  await send(101, 'conversation.open');
  assert.equal(frames.find(f => f.id === 101).result.sessionId, null);
  const input = new Promise(resolve => { wakeInput = resolve; });
  const running = send(102, 'turn.start', { sessionId: null, text: 'Hello' });
  assert.equal((await input).message.content, 'Hello');
  await running;
  const events = frames.filter(f => f.method === 'runtime.event');
  assert.equal(events[0].params.event.type, 'conversation.updated');
  assert.equal(events[0].params.event.sessionId, 'native-session');
  assert.equal(events.find(f => f.params.event.type === 'text.completed').params.event.text, 'Actual SDK shape');
  assert.equal(events.every(f => f.params.operationId === '102'), true);
  assert.ok(frames.indexOf(events.at(-1)) < frames.findIndex(f => f.id === 102));
});
