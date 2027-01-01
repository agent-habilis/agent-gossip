// The mark comes from the original vectors, copied into logo-source/.
// `bun landing/logo.ts` writes the SVG files under public/ from them.
import { readFileSync } from 'node:fs'

const read = (path: string) => readFileSync(new URL(`./logo-source/${path}.svg`, import.meta.url), 'utf8')

// For the mark and the faint drawings: whole units of the 1024 tile cut the path
// data by a third. The hero, the app icon and the favicon keep their decimals, because
// without them the curves have visible corners on a dense screen.
const round = (svg: string) => svg.replace(/ d="[^"]*"/g, (path) => path.replace(/-?\d+\.\d+/g, (n) => String(Math.round(Number(n)))))

/** A layer's content, its gradient ids prefixed so that layers can share a document. */
function layer(path: string, id: string, exact = false): string {
  const svg = exact ? read(path) : round(read(path))
  const inner = svg.slice(svg.indexOf('>') + 1, svg.lastIndexOf('</svg>'))
  return inner.replace(/id="|url\(#/g, (ref) => `${ref}${id}-`)
}

const file = (viewBox: string, body: string) =>
  `<svg xmlns="http://www.w3.org/2000/svg" viewBox="${viewBox}" role="img" aria-label="agent-gossip">${body}</svg>\n`

const art = (name: string, viewBox: string, body: string, fit = '') =>
  `<svg class="${name}" viewBox="${viewBox}"${fit} aria-hidden="true" focusable="false">${body}</svg>`

// Around both balloons, with 24 units of air.
const PAIR = '136 164 815 727'

/** The 2 balloons of the logo, without the tile: the large art of the hero. */
export const pair = (): string =>
  art('pair', PAIR, `<g class="back">${layer('light/3-partner', 'back', true)}</g><g class="front">${layer('light/4-hero', 'front', true)}</g>`)

/** The balloons behind the pair, on a grid of 720 by 640. At scale 1 one is 225 wide. */
const CROWD = [
  { x: 90, y: 70, scale: 0.8, tone: 'light' },
  { x: 360, y: 20, scale: 0.95, tone: 'deep', flip: true },
  { x: 640, y: 90, scale: 0.85, tone: 'light' },
  { x: 40, y: 300, scale: 0.9, tone: 'deep', flip: true },
  { x: 690, y: 330, scale: 1, tone: 'deep' },
  { x: 130, y: 540, scale: 1, tone: 'light' },
  { x: 410, y: 590, scale: 0.9, tone: 'deep', flip: true },
  { x: 650, y: 580, scale: 0.95, tone: 'light', flip: true },
]

export function crowd(): string {
  const outline = / d="([^"]*)"/.exec(round(read('crowd/balloon')))?.[1] ?? ''
  const eyes = [-40.3, 7.5].map((x) => `<rect x="${x}" y="-26.7" width="19.1" height="35.4" rx="9.55"/>`).join('')
  const balloons = CROWD.map(
    ({ x, y, scale, tone, flip }) =>
      `<g class="${tone}" transform="translate(${x} ${y}) scale(${flip ? -scale : scale} ${scale})"><use href="#crowd-balloon"/>${eyes}</g>`,
  )
  const shape = `<defs><path id="crowd-balloon" transform="scale(.390625) translate(-412 -572)" d="${outline}"/></defs>`
  return art('crowd', '0 0 720 640', shape + balloons.join(''), ' preserveAspectRatio="xMaxYMid slice"')
}

const path = (name: string) => / d="([^"]*)"/.exec(read(`dark/${name}`))?.[1] ?? ''

// The balloon of the app icon, redrawn for 16 px: 64 units are 1 pixel there, and an eye is 2 by 3 of them.
// The dark tile holds its contrast on a light and on a dark tab bar.
function favicon(): string {
  const eye = (x: number) => `<rect x="${x}" y="320" width="128" height="192" rx="56" fill="#1c1c1e"/>`
  const balloon = `<path fill="#ffd000" transform="translate(512 512) scale(1.6) translate(-421 -604)" d="${path('4-hero')}"/>`
  return file('0 0 1024 1024', `<rect width="1024" height="1024" rx="230" fill="#1c1c1e"/>${balloon}${eye(448)}${eye(704)}`)
}

export const files = (): Record<string, string> => ({
  'logo/app-icon.svg': read('app-icon/balloon-light'),
  'logo/app-icon-dark.svg': read('app-icon/balloon-dark'),
  // No tile. The yellow and amber of the dark version hold on a dark ground.
  'logo/mark.svg': file('130 179 827 697', `${layer('dark/3-partner', 'p')}${layer('dark/4-hero', 'h')}`),
  'favicon.svg': favicon(),
})

if (import.meta.main) {
  for (const [name, text] of Object.entries(files())) await Bun.write(new URL(`../public/${name}`, import.meta.url), text)
}
