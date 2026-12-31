// Embedded in the approved process command. Discovery never evaluates a module.
import { createInterface } from 'node:readline';
import { readFile } from 'node:fs/promises';
import { createHash } from 'node:crypto';
import * as modules from 'node:module';

const [file, digest] = process.argv.slice(1);
const bytes = await readFile(file);
if (createHash('sha256').update(bytes).digest('hex') !== digest) throw Error('Plugin changed since approval');
const code = file.endsWith('.ts') ? modules.stripTypeScriptTypes(bytes.toString()) : bytes.toString();
console.log = console.error;
const source = 'data:text/javascript;base64,' + Buffer.from(code).toString('base64');
// Only the identity helper is provided. Never resolve dependencies from an unrelated workspace.
const helper = 'data:text/javascript,export%20const%20definePlugin%3Dp%3D%3Ep';
const hooks = modules.registerHooks?.({
  resolve(specifier, context, next) {
    if (context.parentURL === source && specifier === '@neoism/plugin/script') {
      return { shortCircuit: true, url: helper };
    }
    return next(specifier, context);
  },
});
const factory = await import(source).then(module => module.default).finally(() => hooks?.deregister());
let plugin, context;
const tools = new Map(), calls = new Map();
const send = frame => process.stdout.write(JSON.stringify(frame) + '\n');

async function dispatch({ id, method, params: p = {} }) {
  switch (method) {
    case 'initialize': {
      if (plugin || p.protocol !== 'neoism-plugin/2') throw Error('Invalid plugin handshake');
      context = { pluginId: p.pluginId, instanceId: p.instanceId, directory: p.directory, config: p.config };
      plugin = typeof factory === 'function' ? await factory(context) : factory;
      await plugin.initialize?.(context);
      for (const tool of plugin.tools ?? []) {
        if (!tool.id || tools.has(tool.id) || typeof tool.execute !== 'function') throw Error('Invalid or duplicate tool');
        tools.set(tool.id, tool);
      }
      return { protocol: p.protocol, name: plugin.name ?? p.pluginId, version: plugin.version ?? '1.0.0',
        tools: [...tools.values()].map(({ id, description, parameters }) => ({ id, description, parameters })),
        hooks: Object.keys(plugin.hooks ?? {}), eventNamespaces: plugin.events?.namespaces ?? [] };
    }
    case 'tool.invoke': {
      const tool = tools.get(p.tool);
      if (!tool) throw Error('Unknown tool');
      const controller = new AbortController();
      calls.set(id, controller);
      try {
        const result = await tool.execute(p.input, { ...context, sessionId: p.sessionId, signal: controller.signal });
        if (typeof result === 'string') return { output: result };
        return { ...result, output: typeof result.output === 'string' ? result.output : JSON.stringify(result.output) };
      } finally { calls.delete(id); }
    }
    case 'hook.invoke': {
      if (!Object.hasOwn(plugin.hooks ?? {}, p.hook)) throw Error('Unknown hook');
      return (await plugin.hooks[p.hook](p.context, p.value)) ?? p.value;
    }
    case 'event': return plugin.events?.handler?.(p);
    case '$/cancel': return calls.get(p.id)?.abort();
    case 'shutdown': await plugin?.shutdown?.(); process.exit(0);
    default: throw Error('Unsupported method: ' + method);
  }
}

for await (const line of createInterface({ input: process.stdin })) {
  const frame = JSON.parse(line);
  dispatch(frame).then(result => {
    if (frame.id != null) send({ id: frame.id, result: result ?? null });
  }).catch(error => {
    if (frame.id != null) send({ id: frame.id, error: String(error.message ?? error) });
    else console.error(error);
  });
}