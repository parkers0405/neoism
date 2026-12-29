import { expect, test } from "bun:test"
import { createTestRenderer } from "@opentui/core/testing"
import { callbackQuery, type Request } from "./api"
import { mount } from "./index"

test("device authorization shows link and QR while waiting, then completes without another keypress", async () => {
  const tui = await createTestRenderer({ width: 80, height: 40 })
  const approval = Promise.withResolvers<boolean>()
  const url = "https://example.test/device"
  const request: Request = async <T>(path: string) => {
    if (path.endsWith("health")) return { healthy: true, deployment: "local", version: "test" } as T
    if (path.endsWith("configured")) return { providers: [] } as T
    if (path.endsWith("auth-methods")) return { demo: [{ label: "Device", type: "oauth" }] } as T
    if (path.endsWith("authorize")) return { method: "auto", url, instructions: "Enter TEST-1234" } as T
    if (path.endsWith("callback")) return await approval.promise as T
    return [] as T
  }
  async function frame() { await Bun.sleep(18); await tui.renderOnce(); return tui.captureCharFrame() }
  try {
    await mount(tui.renderer, () => request)
    for (let i = 0; i < 3; i++) { tui.mockInput.pressEnter(); await frame() }
    const pending = await frame()
    expect(pending).toContain("Open in browser")
    expect(pending).toContain("TEST-1234")
    tui.mockInput.pressKey("g", { ctrl: true })
    expect(await frame()).toContain("█")
    tui.mockInput.pressKey("l", { ctrl: true })
    expect(await frame()).toContain(url)
    approval.resolve(true)
    expect(await frame()).toContain("demo connected.")
  } finally { tui.renderer.destroy() }
})

test("leaving MCP login stops polling without restarting authorization", async () => {
  const tui = await createTestRenderer({ width: 80, height: 24 })
  let pending: AbortSignal | undefined
  try {
    await mount(tui.renderer, signal => async <T>(path: string) => {
      if (path.endsWith("health")) return { healthy: true, deployment: "local", version: "test" } as T
      if (path.endsWith("catalog")) return { demo: { enabled: false, oauthCapable: true, status: { status: "needs_auth" } } } as T
      if (path.endsWith("auth")) {
        pending = signal
        return { authorizationUrl: "https://example.test/oauth?state=test" } as T
      }
      return [] as T
    })
    const keys = tui.mockInput
    keys.pressArrow("down"); keys.pressArrow("down")
    keys.pressEnter(); await Bun.sleep(20)
    keys.pressEnter(); await Bun.sleep(20)
    keys.pressArrow("down"); keys.pressEnter(); await Bun.sleep(20)
    await tui.renderOnce()
    expect(tui.captureCharFrame()).toContain("Waiting for approval")
    keys.pressEscape(); await Bun.sleep(100)
    expect(pending?.aborted).toBe(true)
    await tui.renderOnce()
    expect(tui.captureCharFrame()).toContain("Authenticate in browser")
  } finally { tui.renderer.destroy() }
})

test("MCP callback must match the login attempt and redirect", () => {
  const url = "https://example.test/auth?state=nonce&redirect_uri=http://localhost:9021/cb"
  expect(() => callbackQuery(url, "http://localhost:9021/cb?code=test&state=old")).toThrow()
  expect(() => callbackQuery(url, "http://localhost:9021/other?code=test&state=nonce")).toThrow()
  expect(callbackQuery(url, "http://localhost:9021/cb?code=a%2Bb&state=nonce")).toBe("code=a%2Bb&state=nonce")
})

test("keyboard search, masked paste, submit once and return to methods", async () => {
  const tui = await createTestRenderer({ width: 72, height: 20 })
  const keys = tui.mockInput
  const writes: unknown[] = []
  const request: Request = async <T>(path: string, method?: string, data?: unknown) => {
    if (method === "PUT") { writes.push([path, data]); return true as T }
    if (path.endsWith("health")) return { healthy: true, deployment: "local", version: "test" } as T
    if (path.endsWith("configured")) return { providers: [] } as T
    if (path.endsWith("auth-methods")) return { openai: [], demo: [{ label: "Secret", type: "api" }] } as T
    return [] as T
  }
  async function frame() { await Bun.sleep(12); await tui.renderOnce(); return tui.captureCharFrame() }
  try {
    await mount(tui.renderer, () => request)
    keys.pressEnter(); expect(await frame()).toContain("openai")
    await keys.typeText("demo"); expect(await frame()).not.toContain("openai")
    keys.pressEnter(); expect(await frame()).toContain("Secret")
    keys.pressEnter(); expect(await frame()).toContain("API key")
    await keys.pasteBracketedText("q-test-key")
    const masked = await frame()
    expect(masked).toContain("••••")
    expect(masked).not.toContain("q-test-key")
    keys.pressEnter(); expect(await frame()).toContain("connected")
    keys.pressEscape(); await Bun.sleep(100); expect(await frame()).toContain("Secret")
    expect(writes).toEqual([["/v2/providers/demo/auth", { type: "api", key: "q-test-key" }]])
  } finally { tui.renderer.destroy() }
})