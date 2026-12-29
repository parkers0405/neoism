import { callbackQuery, segment, type Request } from "./api"
import { setTimeout as delay } from "node:timers/promises"

export type Item = { label: string; hint?: string; open?: Page }
export type Screen = {
  title?: string; note?: string; url?: string; rows?: Item[]
  address?: string; preserveSpaces?: boolean
  visible?: boolean; ready?: boolean
  wait?: (signal: AbortSignal) => Promise<Screen>
  prompt?: string; submit?: (value: string) => Page; search?: boolean
}
export type Page = (api: Request) => Promise<Screen>
type Method = { label: string; type: string }
type Provider = { id: string; name: string; models?: Record<string, unknown> }
type Catalog = { providers: Provider[] }
type MCP = { enabled: boolean; runtimeConnected: boolean; oauthCapable: boolean; status: { status: string } }
type Auth = { url: string; instructions: string; method: string; attemptId?: string }
const mcp = "/v2/plugins/dev.neoism.mcp"
const configured = "/v2/providers/configured"

function result(note: string): Screen { return { title: "Result", note } }

function provider(id: string, methods: Method[]): Page {
  const base = `/v2/providers/${segment(id)}`
  return async () => ({ title: id, rows: methods.map(({ label, type }, method): Item => ({
    label, hint: type, open: async api => {
      if (type === "api") return {
        title: id, prompt: "API key", note: "Save this credential on the running agent.",
        submit: key => async api => {
          const saved = await api<boolean>(`${base}/auth`, "PUT", { type: "api", key })
          return result(saved ? `${id} connected.` : "Key was not saved.")
        },
      }
      const auth = await api<Auth>(`${base}/oauth/authorize`, "POST", { method, inputs: { headless: "true" } })
      if (!auth?.url) throw Error("This provider did not return an authorization URL.")
      const finish = (code?: string): Page => async api => {
        const reply = await api<unknown>(`${base}/oauth/callback`, "POST", { method, code, attemptId: auth.attemptId })
        return result(reply ? `${id} connected.` : "Authorization was not completed.")
      }
      const common = { title: id, url: auth.url, note: auth.instructions || "Open this URL in your browser." }
      return auth.method === "auto" ? { ...common, wait: () => finish()(api) }
        : { ...common, prompt: "Authorization code", submit: finish }
    },
  })) })
}

const providers: Page = async api => {
  const [methods, catalog] = await Promise.all([api<Record<string, Method[]>>("/v2/providers/auth-methods"), api<Catalog>(configured)])
  const active = new Set(catalog.providers.map(p => p.id))
  const priority = ["openai", "anthropic", "google", "xai", "openrouter"]
  const rank = (id: string) => active.has(id) ? -2 : priority.includes(id) ? priority.indexOf(id) : 100
  const ids = Object.keys(methods).sort((a, b) => rank(a) - rank(b) || a.localeCompare(b))
  return { title: "Providers", search: true, rows: ids.map(id => ({ label: id,
    hint: active.has(id) ? "configured" : methods[id].map(m => m.type).filter((v,i,a) => a.indexOf(v) === i).join(" / "), open: provider(id, methods[id]) })) }
}

function server(name: string, entry: MCP): Page {
  const base = `${mcp}/${segment(name)}`
  const authorize: Page = async api => {
    const { authorizationUrl: url } = await api<{ authorizationUrl: string }>(`${base}/auth`, "POST", {})
    if (!url) throw Error("No authorization URL returned.")
    return { title: name, url, note: "If localhost fails to load after approval, paste the full address below and press Enter.",
      wait: async signal => {
        const deadline = Date.now() + 600000
        while (Date.now() < deadline) {
          await delay(2000, undefined, { signal })
          const status = (await api<Record<string, { status: string }>>(mcp))[name]?.status
          if (status === "connected" && !entry.runtimeConnected) return result(`${name} connected.`)
          if (status === "failed") throw Error("Automatic verification failed.")
        }
        throw Error("Login timed out. Go back to start again.")
      },
      prompt: "Callback URL", submit: value => async api => {
        await api(`${base}/auth/callback?${callbackQuery(url, value)}`)
        const status = (await api<Record<string, { status: string }>>(mcp))[name]?.status
        return result(status === "connected" ? `${name} connected.` : `Authorization returned. Status: ${status ?? "unknown"}.`)
      } }
  }
  const action = entry.runtimeConnected ? "disconnect" : "connect"
  const rows: Item[] = [{ label: entry.enabled ? "Disable" : "Enable", open: async api => {
    await api(`${base}/config`, "PATCH", { enabled: !entry.enabled })
    return result(`${name} ${entry.enabled ? "disabled" : "enabled"}.`)
  } }]
  if (entry.enabled) rows.unshift({ label: entry.runtimeConnected ? "Disconnect" : "Connect", open: async api => {
    const ok = await api<boolean>(`${base}/${action}`, "POST", {})
    if (ok === false && action === "connect") return authorize(api)
    return result(ok === false ? "Operation failed." : `${name}: ${action} request completed.`)
  } })
  if (entry.oauthCapable) rows.push({ label: "Authenticate in browser", open: authorize })
  return async () => ({ title: name, note: entry.status.status, rows })
}

const servers: Page = async api => {
  const catalog = await api<Record<string, MCP>>(`${mcp}/catalog`)
  return { title: "MCP servers", rows: Object.entries(catalog).map(([name, entry]) => ({
    label: name, hint: entry.status.status, open: server(name, entry),
  })) }
}

export const home: Page = async api => {
  const health = await api<{ deployment: string; version: string; healthy: boolean }>("/v2/health")
  if (health.deployment !== "local" || !health.healthy) throw Error("Setup requires a healthy standalone instance.")
  const catalog = await api<{ name: string; mode: string; hidden?: boolean; description?: string }[]>("/v2/agents")
  const agents = catalog.filter(agent => !agent.hidden)
  return { rows: [
    { label: "Providers", hint: "API keys + OAuth", open: providers },
    { label: "Models", hint: "Configured catalog", open: async api => {
      const { providers } = await api<Catalog>(configured)
      return { title: "Models", search: true, rows: providers.flatMap(p => Object.keys(p.models ?? {}).map(label => ({ label, hint: p.id }))) }
    } },
    { label: "MCP servers", hint: "Connections + OAuth", open: servers },
    { label: "Agents", hint: `${agents.length} available`, open: async () => ({ title: "Agents", rows: agents.map(a => ({
      label: a.name, hint: a.mode, open: async () => ({ title: a.name, note: a.description || a.mode }),
    })) }) },
    { label: "Diagnostics", hint: "Runtime", open: async api => {
      const runtime = await api<Record<string, unknown>>("/v2/runtime")
      return { title: "Diagnostics", rows: Object.entries({ ...health, ...runtime })
        .filter(([key,v]) => typeof v === "boolean" || ["deployment", "version", "tenantResolver", "providerCredentialStore"].includes(key))
        .map(([label,v]) => ({ label, hint: String(v) })) }
    } },
  ] }
}