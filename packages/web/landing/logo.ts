// The mark comes from the original vectors, copied into logo-source/.
// `bun landing/logo.ts` writes the SVG files under public/ from them.
import { readFileSync } from 'node:fs'

const read = (path: string) => readFileSync(new URL(`./logo-source/${path}.svg`, import.meta.url), 'utf8')

// Whole units of the 1024 tile are under half a pixel at any size the page
// draws, and they cut the path data by a third.
const round = (svg: string) => svg.replace(/ d="[^"]*"/g, (path) => path.replace(/-?\d+\.\d+/g, (n) => String(Math.round(Number(n)))))

/** A layer's content, its gradient ids prefixed so that layers can share a document. */
function layer(path: string, id: string): string {
  const svg = round(read(path))
  const inner = svg.slice(svg.indexOf('>') + 1, svg.lastIndexOf('</svg>'))
  return inner.replace(/id="|url\(#/g, (ref) => `${ref}${id}-`)
}

const file = (viewBox: string, body: string) =>
  `<svg xmlns="http://www.w3.org/2000/svg" viewBox="${viewBox}" role="img" aria-label="agent-gossip">${body}</svg>\n`

/** The third version of the logo, without its tile: the large art of the hero. */
export function crowd(): string {
  const layers = ['1-far', '2-mid', '3-partner', '4-hero']
  const body = layers.map((name) => `<g class="${name.slice(2)}">${layer(`crowd/${name}`, name.slice(2))}</g>`).join('')
  return `<svg class="crowd" viewBox="0 0 1024 1024" aria-hidden="true" focusable="false">${body}</svg>`
}

const path = (name: string) => / d="([^"]*)"/.exec(round(read(`mark/${name}`)))?.[1] ?? ''

// At 16 px the pair is drawn edge to edge with heavier dots, so they survive.
// The dark tile holds its contrast on a light and on a dark tab bar.
function favicon(): string {
  const dots = [297, 412, 527].map((x) => `<circle cx="${x}" cy="570" r="48"/>`).join('')
  const pair = `<path fill="#b27b02" d="${path('3-partner')}"/><path fill="#ffd000" d="${path('4-hero')}"/><g fill="#1c1c1e">${dots}</g>`
  return file('0 0 1024 1024', `<rect width="1024" height="1024" rx="230" fill="#1c1c1e"/><g transform="translate(512 517) scale(1.24) translate(-525 -517)">${pair}</g>`)
}

export const files = (): Record<string, string> => ({
  'logo/app-icon.svg': round(read('app-icon/b-talk-listen-light')),
  'logo/app-icon-dark.svg': round(read('app-icon/b-talk-listen-dark')),
  // No tile. The yellow and amber of the dark version hold on a dark ground.
  'logo/mark.svg': file('120 182 800 670', `${layer('mark/3-partner', 'p')}${layer('mark/4-hero', 'h')}`),
  'favicon.svg': favicon(),
})

if (import.meta.main) {
  for (const [name, text] of Object.entries(files())) await Bun.write(new URL(`../public/${name}`, import.meta.url), text)
}
