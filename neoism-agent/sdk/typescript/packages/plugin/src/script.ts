import type { InitializeContext, NeoismPlugin, PluginTool, ToolContext, ToolResult } from "./index.js";

export type ScriptContext = Omit<InitializeContext, "host" | "client">;

export interface ScriptPlugin extends Pick<NeoismPlugin, "name" | "version" | "hooks" | "events"> {
  initialize?(context: ScriptContext): void | Promise<void>;
  shutdown?(): void | Promise<void>;
  tools?: Array<Omit<PluginTool, "execute"> & {
    execute(input: unknown, context: ScriptContext & Pick<ToolContext, "sessionId" | "signal">):
      string | ToolResult | Promise<string | ToolResult>;
  }>;
}

export function definePlugin<T extends ScriptPlugin | ((context: ScriptContext) => ScriptPlugin | Promise<ScriptPlugin>)>(plugin: T): T {
  return plugin;
}