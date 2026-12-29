import { createCliRenderer } from "@opentui/core"
import { mkdirSync, existsSync, readFileSync, writeFileSync, mkdtempSync } from "node:fs"
import { wizard, profile } from "./wizard"
import { pairing } from "./pairing"
import { homedir, tmpdir } from "node:os"
import { join } from "node:path"
import { client } from "./api"
import { mount } from "./index"

if (!process.stdin.isTTY || !process.stdout.isTTY) throw Error("Run this preview in Terminal.")
const home = process.argv.includes("--wizard") ? mkdtempSync(join(tmpdir(), "neoism-preview-")) : join(homedir(), "Library/Application Support/Neoism Setup Preview")
const workspace = join(home, "workspace")
mkdirSync(workspace, { recursive: true, mode: 0o700 })
const portFile = join(home, "preview-port")
const listener = Bun.listen({ hostname: "127.0.0.1", port: existsSync(portFile) ? Number(readFileSync(portFile, "utf8")) : 0, socket: { data() {} } })
const port = listener.port
listener.stop(true)
if (!existsSync(portFile)) writeFileSync(portFile, String(port), { flag: "wx" })
const credential = join(home, "instance-token")
let token = ""
let agent: ReturnType<typeof Bun.spawn> | undefined
async function start() {
token = readFileSync(credential, "utf8").trim()
if (!token) throw Error("Preview credential is empty.")
agent = Bun.spawn(["/Applications/Neoism.app/Contents/MacOS/neoism-agent", "serve", "--hostname", "127.0.0.1", "--port", String(port)], {
  cwd: workspace, stdin: "ignore", stdout: "ignore", stderr: "ignore",
  env: { HOME: home, PATH: process.env.PATH, XDG_DATA_HOME: join(home,"data"), XDG_CONFIG_HOME: join(home,"config"),
    NEOISM_AGENT_STATE_DIR: join(home,"state"), NEOISM_AGENT_AUTH_PATH: join(home,"state/auth.json"),
    NEOISM_AGENT_HEADLESS: "true", NEOISM_AGENT_TOKEN: token },
})
  const get = client(token, AbortSignal.timeout(15000), port)
  for (let i = 0; ; i++) {
    if (agent.exitCode !== null || i >= 100) throw Error("Preview Agent did not start. Close any existing preview and retry.")
    try { await get("/v2/agents"); break } catch { await Bun.sleep(100) }
  }
}
const stop = () => { if (agent?.exitCode === null) agent.kill() }
process.on("exit", stop)
for (const signal of ["SIGHUP", "SIGTERM", "SIGINT"] as const) process.once(signal, () => process.exit())
try {
  const first = !existsSync(credential)
  if (!first) await start()
  const renderer = await createCliRenderer({ exitOnCtrlC: false, useMouse: false })
  const closed = new Promise<void>(resolve => renderer.once("destroy", resolve))
  await mount(renderer, signal => (path, method, data) => client(token, signal, port)(path, method, data), async api => {
    const saved = profile(home)
    return pairing(saved?.address ?? `http://127.0.0.1:${port}`, credential, true, saved?.name)(api)
  }, first ? wizard(home, port, start) : undefined)
  await closed
} finally {
  stop()
  await agent?.exited
}