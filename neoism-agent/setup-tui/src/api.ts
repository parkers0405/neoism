export type Request = <T>(path: string, method?: string, data?: unknown) => Promise<T>

export function client(token: string, signal: AbortSignal, port = 4096): Request {
  return async <T>(path: string, method = "GET", data?: unknown) => {
    const response = await fetch(`http://127.0.0.1:${port}${path}`, {
      method, redirect: "error", proxy: "", signal: AbortSignal.any([signal, AbortSignal.timeout(path.endsWith("/oauth/callback") ? 600000 : 30000)]),
      headers: { Authorization: `Bearer ${token}`, "Content-Type": "application/json" },
      body: data === undefined ? undefined : JSON.stringify(data),
    }).catch(() => { throw Error("Agent unreachable or timed out. Check the running instance.") })
    if (!response.ok) {
      await response.body?.cancel()
      if (response.status === 401) throw Error("Instance authentication failed. Check the container configuration.")
      if (response.status === 403) throw Error("This operation requires standalone owner access.")
      throw Error(`Agent returned HTTP ${response.status}. Check the configuration and retry.`)
    }
    const text = await response.text()
    if (!text || response.headers.get("content-type")?.startsWith("text/html")) return undefined as T
    try { return JSON.parse(text) as T } catch { throw Error("Unexpected response from the agent.") }
  }
}

export function segment(value: string) {
  if (!value || value === "." || value === ".." || /[\\/]/.test(value)) throw Error("Invalid identifier")
  return encodeURIComponent(value)
}

export function callbackQuery(authorize: string, pasted: string) {
  const params = new URL(authorize).searchParams
  const returned = URL.parse(pasted)
  const state = params.get("state")
  const code = returned?.searchParams.get("code")
  if (!returned || !code || !state || returned.searchParams.get("state") !== state) {
    throw Error("Paste the complete callback URL from this authorization attempt.")
  }
  const redirect = URL.parse(params.get("redirect_uri") ?? "")
  if (redirect && (redirect.origin !== returned.origin || redirect.pathname !== returned.pathname)) {
    throw Error("Unexpected redirect address.")
  }
  return new URLSearchParams({ code, state }).toString()
}