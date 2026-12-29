import { bg, fg, StyledText } from "@opentui/core"

// Trace of rune/app/assets/splash/neoism-wordmark.png. Keep the narrow
// counters open and the stepped right edges shaded at terminal resolution.
const artwork = [
  "........... ........... ........... .....##+... ........... ...........",
  "........... ........... ........... ....###+... ........... ...........",
  "........... ........... ........... ........... ........... ...........",
  ".########+. ..#######+. ..#######+. ...#####+.. ..#######+. .########+.",
  "##########+ .#########+ .#########+ ..######+.. .########+. ##########+",
  "##########+ ##########+ ##########+ ..######+.. ########+.. ##########+",
  "###+...###+ ###+...###+ ###+...###+ ....###+... ###+....... ##+.##+.##+",
  "###+...###+ ##########+ ###+...###+ ....###+... .########+. ##+.##+.##+",
  "###+...###+ #########+. ###+...###+ ....###+... ..########+ ##+.##+.##+",
  "###+...###+ ###+....... ###+...###+ ....###+... .......###+ ##+.##+.##+",
  "###+...###+ ##########. ##########+ ..########+ .#########+ ##+.##+.##+",
  "###+...###+ .########+. .########+. .########+. #########+. ##+.##+.##+",
  "##+....##+. ..######+.. ..######+.. .#######+.. ########+.. ##..##..##.",
]
const palette = ["#000000", "#a8240f", "#e0461a", "#ff8f1f", "#ffd43b", "#fff6c2", "#e8e8e8", "#999999"]
const tau = 2 * Math.PI

// Sample Rune's seeded PixelFire plumes at half resolution. Each terminal
// cell holds two square pixels, with independent upper and lower colors.
export function wordmark(compact: boolean) {
  const columns = Array.from({ length: 6 }, (_, letter) => {
    let seed = letter + 1
    const rand = () => ((seed = Math.imul(seed, 1664525) + 1013904223) >>> 8) / 16777216
    const plumes = Array.from({ length: 4 }, (_, i) => ({
      x: i * 4 + 2 * rand(), radius: 1.2 + rand(), length: 5 + 5 * rand(), offset: rand() * tau,
    }))
    const xs = compact ? [0, 2, 3, 5, 7, 8, 10] : [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10]
    if (letter !== 5) xs.push(11)
    return xs.map(x => {
      const ink = artwork.flatMap((row, y) => {
        if (compact && [1, 5, 8, 11].includes(y)) return []
        const pixel = row[letter * 12 + x]
        return [pixel === "#" ? 6 : pixel === "+" ? 7 : 0]
      })
      return { ink, top: ink.findIndex(Boolean), plumes, x: x * 1.3 }
    })
  }).flat()
  const above = compact ? 5 : 7
  return Array.from({ length: 32 }, (_, frame) => {
    const phase = frame * tau / 32
    const pixels = columns.map(({ ink, top, plumes, x }) => {
      const line = Array<number>(above).fill(0).concat(ink)
      if (top < 0) return line
      let reach = 1.5
      for (const p of plumes) {
        const distance = (x - p.x - Math.sin(phase + p.offset) * 1.1) / p.radius
        const pulse = 0.6 + 0.4 * Math.sin(phase * 2 + p.offset)
        reach = Math.max(reach, 1.5 + p.length * pulse * Math.exp(-distance * distance))
      }
      const scale = compact ? 2.5 : 1.8
      for (let y = 0; y * scale < reach; y++) {
        const rise = y * scale
        const heat = (1 - rise / reach) * (0.88 + 0.1 * Math.sin(phase + x)) + Math.sin(rise * 0.9 + x * 0.7 - phase * 3) * 0.07
        if (heat > 0.02) line[above - 1 + top - y] = Math.min(5, 1 + Math.floor(heat * 5))
      }
      return line
    })
    return Array.from({ length: pixels[0].length / 2 }, (_, row) => new StyledText(pixels.map(line => {
      const upper = line[row * 2], lower = line[row * 2 + 1]
      return bg(palette[lower])(fg(palette[upper])(upper === lower ? " " : "▀"))
    })))
  })
}