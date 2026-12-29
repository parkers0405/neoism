import { createCliRenderer, TextRenderable, type CliRenderer, link, StyledText, MAX_LINK_URL_BYTES } from "@opentui/core"
import { encode } from "uqr"
import { client, type Request } from "./api"
import { home, type Page, type Screen } from "./pages"
import { wordmark } from "./wordmark"
import { pairing } from "./pairing"
import { profile, wizard } from "./wizard"
import { existsSync, readFileSync } from "node:fs"

const bg = "#000000", panel = bg, muted = "#aaaaaa", white = "#ffffff", accent = white
const clean = (value: string) => value.replace(/[\x00-\x1f\x7f-\x9f]/g, " ")

export function mount(renderer: CliRenderer, connect: (signal: AbortSignal) => Request, pair = pairing("http://127.0.0.1:4096"), initial: Page = home) {
  renderer.setBackgroundColor(bg)
  const lines: TextRenderable[] = []
  const frames = new Map<number, ReturnType<typeof wordmark>>()
  let timer: ReturnType<typeof setInterval> | undefined
  function stopFire() { clearInterval(timer); timer = undefined }
  renderer.once("destroy", stopFire)
  const stack: { page: Page; index: number; query: string }[] = [{ page: initial, index: 0, query: "" }]
  let onboarding = initial !== home
  let screen: Screen = { title: "" }, secret = "", busy = false, error = ""
  let controller = new AbortController()
  let showUrl = false, qr: string[] = [], notice = ""
  const current = () => stack[stack.length - 1]
  const filtered = () => screen.rows?.filter(item => item.label.toLowerCase().includes(current().query.toLowerCase())) ?? []
  function draw() {
    const width = Math.max(12, Math.min(renderer.width - 4, Math.max(70, qr[0]?.length ?? 0)))
    const height = renderer.height
    const x = Math.max(0, Math.floor((renderer.width - width) / 2))
    const rows = filtered()
    const frame: { content: string | StyledText; fg: string; bg: string }[] = []
    const push = (content = "", fg = white, background = bg) => {
      const text = clean(content).slice(0, width)
      frame.push({ content: text.padEnd(width), fg, bg: background })
    }
    const pair = (left: string, right: string) => {
      const suffix = right.slice(0, Math.floor(width / 2))
      return left.slice(0, width - suffix.length - 2).padEnd(width - suffix.length - 1) + suffix
    }
    const compact = renderer.width < 120 || height < 36
    const logoWidth = compact ? 47 : 71
    const logoHeight = compact ? 7 : 10
    const fire = stack.length === 1 && !screen.address && height >= 20 && width >= 47
    stopFire()
    if (fire) {
      const art = frames.get(logoWidth) ?? wordmark(compact)
      frames.set(logoWidth, art)
      const currentFrame = () => art[Math.floor(performance.now() * 0.016) % art.length]
      for (const content of currentFrame()) frame.push({ content, fg: white, bg })
      timer ??= setInterval(() => {
        currentFrame().forEach((content, i) => { lines[i].content = content })
      }, 1000 / 16)
      push()
    } else {
      if (stack.length === 1 && height >= 14 && !screen.address) push("NEOISM".padStart(Math.floor(width / 2) + 3))
    }
    if (screen.title) push(pair("  " + screen.title, busy ? "working…" : stack.length === 1 ? "" : "esc  back"), accent, panel)
    if (screen.note) {
      const note = clean(screen.note)
      for (let i = 0; i < Math.min(note.length, (width - 4) * 3); i += width - 4) push("  " + note.slice(i, i + width - 4), muted, panel)
    }
    if (screen.address) {
      for (let i = 0; i < screen.address.length; i += width) push(screen.address.slice(i, i + width))
      if (notice) push(notice, muted)
    }
    if (screen.url || (screen.address && qr.length)) {
      const url = screen.url ?? screen.address!
      const canLink = screen.url && url.length <= MAX_LINK_URL_BYTES
      if (canLink) {
        const title = `  Open in browser ↗   ${new URL(url).host}`.slice(0, width)
        frame.push({ content: new StyledText([link(url)(title)]), fg: accent, bg })
      }
      if (screen.wait) push("  Waiting for approval…", muted)
      if (notice) push(notice, accent)
      const chunks = Math.ceil(url.length / width)
      const size = Math.max(1, height - frame.length - 5)
      const offset = Math.min(current().index, Math.max(0, chunks - size))
      current().index = offset
      if (qr.length) {
        if (qr.length > size || qr[0].length > width) push(`Enlarge to ${qr[0].length + 4} × ${qr.length + frame.length + 5} or use Ctrl+Y`, muted)
        else for (const row of qr) push(row.padStart(Math.floor((width + row.length) / 2)), "#000000", "#ffffff")
      } else if (showUrl || !canLink) {
        for (let i = offset; i < Math.min(chunks, offset + size); i++) push(url.slice(i * width, (i + 1) * width), accent)
      }
    }
    if (screen.search) push("  / " + (current().query || "Filter…"), current().query ? white : muted, panel)
    if (screen.prompt) push(`  ${screen.prompt}   ${screen.visible ? secret.slice(-Math.max(1, width - screen.prompt.length - 6)) : "•".repeat(Math.min(24, secret.length))}▏`, white, panel)
    if (error) push("  " + error, "#ff9393", panel)
    if (screen.title) push()
    const limit = Math.max(1, height - frame.length - 3)
    const index = current().index
    const start = Math.max(0, Math.min(index - Math.floor(limit / 2), rows.length - limit))
    if (screen.rows && !rows.length) push("  No entries", muted, panel)
    rows.slice(start, start + limit).forEach((row, n) => {
      const active = screen.url ? rows.length === 1 : n + start === index
      push(pair((active ? " ▸ " : "   ") + row.label, row.hint ?? ""), active ? bg : white, active ? accent : panel)
    })
    push()
    if (screen.address) push(" ctrl+y copy URL   ctrl+g QR   esc back", muted)
    else if (screen.url) push(" ctrl+y copy   ctrl+g QR   ctrl+l URL   esc back", muted)
    else push(pair(screen.prompt ? " enter  submit   ctrl+u  clear" : " ↑↓  move   enter  select", stack.length > 1 ? "esc  back" : onboarding ? "ctrl+c quit" : "r  refresh   q  quit"), muted)
    const y = Math.max(0, Math.floor((height - frame.length) / 2))
    while (lines.length > frame.length) lines.pop()!.destroy()
    frame.forEach((row, i) => {
      let line = lines[i]
      if (!line) {
        line = new TextRenderable(renderer, { position: "absolute", height: 1, wrapMode: "none" })
        renderer.root.add(line)
        lines.push(line)
      }
      const logo = fire && i < logoHeight
      Object.assign(line, row, { left: logo ? Math.floor((renderer.width - logoWidth) / 2) : x, top: y + i, width: logo ? logoWidth : width })
    })
  }
  async function load(page: Page) {
    controller.abort()
    const next = controller = new AbortController()
    busy = true
    secret = error = ""
    qr = []; showUrl = false; notice = ""
    screen = { title: "Connecting" }
    draw()
    try {
      const result = await page(connect(next.signal))
      if (next.signal.aborted) return
      if (result.ready || page === home) {
        onboarding = false
        stack.splice(0, stack.length, { page: home, index: 0, query: "" })
      }
      if (page === home) result.rows?.push({ label: "Pairing", hint: "Instance URL + password", open: pair })
      if (result.url) {
        const target = URL.parse(result.url)
        if (!target || target.protocol !== "https:" || target.username || target.password) throw Error("Invalid HTTPS sign-in link.")
        result.url = target.href
      }
      screen = result
      current().index = Math.min(current().index, Math.max(0, filtered().length - 1))
    } catch (e) {
      if (next.signal.aborted) return
      screen = { title: "Request failed" }
      error = e instanceof Error ? e.message : "Request failed"
    }
    busy = false
    draw()
    if (screen.wait) {
      try {
        const result = await screen.wait(next.signal)
        if (next.signal.aborted) return
        screen = result
        secret = ""
        qr = []
      } catch (e) {
        if (next.signal.aborted) return
        screen.wait = undefined
        error = e instanceof Error ? e.message : "Authorization failed."
      }
      draw()
    }
  }
  function enter(page: Page) {
    // Mutations and OAuth starts must never replay on Back or refresh.
    stack.push({ page, index: 0, query: "" })
    void load(page)
  }
  function input(value: string) {
    if (busy) return
    if (screen.prompt) secret = (secret + value.replace(/[\r\n]/g, "")).slice(0, 16384)
    else if (screen.search) { current().query = clean(current().query + value).slice(0, 128); current().index = 0 }
    draw()
  }
  renderer.keyInput.on("paste", e => input(new TextDecoder().decode(e.bytes)))
  renderer.keyInput.on("keypress", key => {
    const name = key.name
    if ((key.ctrl && name === "c") || (name === "q" && !screen.prompt && !screen.search)) {
      controller.abort(); renderer.destroy(); return
    }
    if (name === "escape") {
      if (busy && onboarding) return
      if (qr.length) { qr = []; draw(); return }
      if (screen.ready) { void load(home); return }
      if (stack.length === 1) return
      stack.pop()
      void load(current().page); return
    }
    if (busy) return
    const state = current()
    if (screen.address && key.ctrl && name === "y") {
      notice = renderer.copyToClipboardOSC52(screen.address) ? "Copy requested." : "Select the address above to copy."
      draw(); return
    }
    if ((screen.url || (screen.address && name === "g")) && key.ctrl && ["g", "l", "y"].includes(name)) {
      const url = (screen.url ?? screen.address)!
      notice = ""
      if (name === "g" && !qr.length) {
        try {
          const { data } = encode(url, { border: 4 })
          for (let i = 0; i < data.length; i += 2) {
            qr.push(data[i].map((dark, x) => dark ? data[i+1]?.[x] ? "█" : "▀" : data[i+1]?.[x] ? "▄" : " ").join(""))
          }
        } catch { notice = "Link too long for QR. Use Ctrl+Y." }
      } else {
        qr = []
        if (name === "l") showUrl = !showUrl
        if (name === "y") {
          const copied = renderer.copyToClipboardOSC52(url)
          notice = copied ? "Copy requested. Ctrl+L shows the URL." : "Select and copy the URL below."
          if (!copied) showUrl = true
        }
      }
      draw(); return
    }
    if (name === "return") {
      const action = screen.submit && secret.trim() ? screen.submit(screen.preserveSpaces ? secret : secret.trim()) : filtered()[screen.url ? 0 : state.index]?.open
      if (action) {
        if (onboarding) {
          if (screen.prompt && !secret.trim()) return
        } else if (screen.submit || screen.url) stack.pop()
        enter(action)
      }
      return
    }
    if (name === "up" || name === "down") {
      state.index = Math.max(0, Math.min(screen.url ? Infinity : filtered().length - 1, state.index + (name === "up" ? -1 : 1)))
    } else if (screen.search || screen.prompt) {
      if (name === "backspace" || (key.ctrl && name === "u")) {
        secret = key.ctrl ? "" : secret.slice(0, -1)
        state.query = key.ctrl ? "" : state.query.slice(0, -1)
        state.index = 0
      } else if (!key.ctrl && !key.meta && key.sequence.length === 1) return input(key.sequence)
    } else if (!onboarding && stack.length === 1 && name === "r") { void load(home); return }
    draw()
  })
  renderer.on("resize", draw)
  return load(initial)
}

if (import.meta.main) {
  let token = process.env.NEOISM_AGENT_TOKEN
  const dir = "/var/lib/neoism/state"
  const file = process.env.NEOISM_AGENT_MODE === "standalone" ? `${dir}/instance-token` : undefined
  const first = file && process.env.NEOISM_FIRST_RUN === "1" && !token && !existsSync(file)
  if ((!token && !first) || !process.stdin.isTTY || !process.stdout.isTTY) {
    console.error("Run setup in a standalone container with docker exec -it <container> neoism-agent setup")
    process.exit(1)
  }
  delete process.env.NEOISM_AGENT_TOKEN
  const renderer = await createCliRenderer({ exitOnCtrlC: false, useMouse: false })
  const initial = first ? wizard(dir, 4096, async () => {
    token = readFileSync(file!, "utf8").trim()
    const check = client(token, AbortSignal.timeout(30000))
    for (let i = 0; ; i++) {
      try { await check("/v2/agents"); return } catch {
        if (i >= 100) throw Error("Settings saved. Check the container logs and reopen setup.")
        await Bun.sleep(250)
      }
    }
  }) : home
  await mount(renderer, signal => (path, method, data) => client(token!, signal)(path, method, data), async api => {
    const saved = file ? profile(dir) : undefined
    return pairing(process.env.NEOISM_INSTANCE_URL || saved?.address || "http://127.0.0.1:4096", file && `${file}.next`, false, saved?.name)(api)
  }, initial)
}