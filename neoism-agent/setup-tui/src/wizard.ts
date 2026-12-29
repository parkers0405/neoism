import { existsSync, readFileSync, writeFileSync, renameSync } from "node:fs"
import { randomUUID } from "node:crypto"
import { join } from "node:path"
import { saveCredential } from "./pairing"
import { home, type Page, type Screen } from "./pages"

export type Profile = { name: string; address: string; mode: string }
export function profile(dir: string): Profile | undefined {
  const path = join(dir, "instance.json")
  return existsSync(path) ? JSON.parse(readFileSync(path, "utf8")) : undefined
}

export function wizard(dir: string, port: number, start: (settings: Profile) => Promise<void>): Page {
  const welcome: Page = async () => ({
    title: "Welcome to Neoism", prompt: "Instance name", visible: true,
    submit: name => password(name),
  })
  const password = (name: string, note?: string): Page => async () => ({
    title: name, note: note ?? "Choose a unique password to pair with Rune.", prompt: "Password", preserveSpaces: true,
    submit: secret => async () => ({
      title: name, prompt: "Confirm password", preserveSpaces: true,
      submit: repeat => repeat !== secret ? password(name, "Passwords did not match. Try again.") : async () => {
        const finish = (settings: Profile): Page => async api => {
          const token = join(dir, "instance-token")
          if (existsSync(token)) throw Error("Already configured. Reopen setup.")
          const tmp = join(dir, `instance-${randomUUID()}.tmp`)
          writeFileSync(tmp, JSON.stringify(settings), { mode: 0o600, flag: "wx" })
          renameSync(tmp, join(dir, "instance.json"))
          saveCredential(token, secret, true)
          await start(settings)
          const menu = await home(api)
          return { title: `${name} is ready`, address: settings.address, ready: true,
            note: "Rune: Pair > Instance. Use this address and your password.",
            rows: [{ label: "Connect a provider", open: menu.rows![0].open }, { label: "Finish setup", open: home }] }
        }
        const address = (mode: string, note?: string): Page => async () => ({
          title: mode, visible: true, prompt: mode === "Public HTTPS" ? "HTTPS URL" : "Laptop port",
          note: note ?? (mode === "Public HTTPS" ? "Enter your existing HTTPS endpoint. DNS and TLS are configured separately." : `Forward this laptop port to 127.0.0.1:${port} on the host using SSH.`),
          submit: input => {
            if (mode === "Public HTTPS") {
              const url = URL.parse(input)
              if (url?.protocol !== "https:" || url.username || url.password || url.search || url.hash) return address(mode, "Use a valid HTTPS base URL without credentials or query parameters.")
              return finish({ name, mode, address: url.href.replace(/\/$/, "") })
            }
            if (!/^\d{1,5}$/.test(input) || Number(input) < 1 || Number(input) > 65535) return address(mode, "Enter a port from 1 to 65535.")
            return finish({ name, mode, address: `http://127.0.0.1:${Number(input)}` })
          },
        })
        return { title: "How will you connect?", rows: [
          { label: "Local", hint: `127.0.0.1:${port}`, open: finish({ name, mode: "Local", address: `http://127.0.0.1:${port}` }) },
          { label: "Private / SSH", hint: "Port forwarding", open: address("Private / SSH") },
          { label: "Public HTTPS", hint: "Existing domain", open: address("Public HTTPS") },
        ] } satisfies Screen
      },
    }),
  })
  return welcome
}