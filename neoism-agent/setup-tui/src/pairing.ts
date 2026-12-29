import { pbkdf2Sync, randomUUID } from "node:crypto"
import { renameSync, writeFileSync } from "node:fs"
import type { Page } from "./pages"

export function saveCredential(file: string, password: string, initial = false) {
  const token = pbkdf2Sync(password, "Neoism01", 600000, 32, "sha256").toString("hex").toUpperCase()
  const temp = initial ? file : `${file}.${randomUUID()}`
  writeFileSync(temp, token + "\n", { mode: 0o600, flag: "wx" })
  if (!initial) renameSync(temp, file)
}

export function pairing(address: string, file?: string, preview = false, name?: string): Page {
  return async () => {
    const url = URL.parse(address)
    if (!url || url.username || url.password || url.search || url.hash ||
        !(url.protocol === "https:" || (url.protocol === "http:" && ["localhost", "127.0.0.1", "[::1]"].includes(url.hostname)))) {
      throw Error("Set NEOISM_INSTANCE_URL to the HTTPS base URL or a loopback URL.")
    }
    const restart = preview ? "Quit and reopen the preview" : "Restart the container"
    return {
      title: name ? `Pairing / ${name}` : "Pairing", address: url.href.replace(/\/$/, ""),
      note: preview ? "Use this URL on this Mac while the preview is running." : url.protocol === "http:" ? "Local only. Check the published port or SSH tunnel." : "In Rune choose Pair > Instance.",
      rows: file ? [{ label: "Set new password", open: async () => ({
        title: "Instance password", prompt: "New password", preserveSpaces: true,
        note: "Use a unique password. Changes apply after restart.",
        submit: password => async () => ({
          title: "Instance password", prompt: "Confirm password", preserveSpaces: true,
          submit: confirmation => async () => {
            if (password !== confirmation) throw Error("Passwords did not match. Nothing changed.")
            // Rune's instance_credential and the standalone entrypoint use this format.
            saveCredential(file, password)
            return { title: "Password saved", note: `${restart} to activate it, then pair again in Rune.` }
          },
        }),
      }) }] : undefined,
    }
  }
}