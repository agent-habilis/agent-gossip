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

const eyes = (x: number, y: number, size: number, apart: number, fill = '#1c1c1e') =>
  [x - apart / 2, x + apart / 2].map((cx) => `<circle cx="${cx}" cy="${y}" r="${size / 2}" fill="${fill}"/>`).join('')

// Around the balloon, with a few units of air.
const BALLOON = '152 359 544 512'

// The app icon draws the balloon 1.28 times as large, where an eye is 112 wide and the 2 are 192 apart.
const FACE = eyes(481.2, 550.9, 87.5, 150)

/** The balloon of the app icon, without the tile: the large art of the hero. */
export const mascot = (): string => art('mascot', BALLOON, layer('light/4-hero', 'mascot', true) + FACE)

/** The balloons behind the mascot, on a grid of 720 by 640. At scale 1 one is 225 wide. */
const CROWD = [
  { x: 90, y: 70, scale: 0.8, tone: 'light' },
  { x: 360, y: 34, scale: 0.95, tone: 'deep', flip: true },
  { x: 640, y: 90, scale: 0.85, tone: 'light' },
  { x: 40, y: 300, scale: 0.9, tone: 'deep', flip: true },
  { x: 680, y: 330, scale: 0.7, tone: 'deep' },
  { x: 110, y: 540, scale: 1, tone: 'light' },
  { x: 410, y: 590, scale: 0.9, tone: 'deep', flip: true },
  { x: 650, y: 580, scale: 0.95, tone: 'light', flip: true },
]

export function crowd(): string {
  const outline = / d="([^"]*)"/.exec(round(read('crowd/balloon')))?.[1] ?? ''
  const face = eyes(-6.85, -9, 37.3, 63.9, 'inherit')
  const balloons = CROWD.map(
    ({ x, y, scale, tone, flip }) =>
      `<g class="${tone}" transform="translate(${x} ${y}) scale(${flip ? -scale : scale} ${scale})"><use href="#crowd-balloon"/>${face}</g>`,
  )
  const shape = `<defs><path id="crowd-balloon" transform="scale(.390625) translate(-412 -572)" d="${outline}"/></defs>`
  return art('crowd', '0 0 720 640', shape + balloons.join(''), ' preserveAspectRatio="xMaxYMid slice"')
}

const path = (name: string) => / d="([^"]*)"/.exec(read(`dark/${name}`))?.[1] ?? ''

// The balloon of the app icon, redrawn for 16 px: 64 units are 1 pixel there, and an eye fills 2 by 2 of them.
// The dark tile holds its contrast on a light and on a dark tab bar.
function favicon(): string {
  const balloon = `<path fill="#ffd000" transform="translate(512 512) scale(1.6) translate(-421 -604)" d="${path('4-hero')}"/>`
  return file('0 0 1024 1024', `<rect width="1024" height="1024" rx="230" fill="#1c1c1e"/>${balloon}${eyes(608, 448, 128, 192)}`)
}

export const files = (): Record<string, string> => ({
  'logo/app-icon.svg': read('app-icon/balloon-light'),
  'logo/app-icon-dark.svg': read('app-icon/balloon-dark'),
  // The balloon of the app icon with no tile: the yellow of the dark version holds on a dark ground.
  'logo/mascot.svg': file(BALLOON, layer('dark/4-hero', 'h', true) + FACE),
  // For the bar, at 36 by 34 px: each eye fills 5 by 5 whole pixels.
  'logo/mark.svg': file('0 0 36 34', `<g transform="scale(${36 / 544}) translate(-152 -359)">${layer('dark/4-hero', 'h')}</g>${eyes(21.5, 12.5, 5, 8)}`),
  'favicon.svg': favicon(),
})

if (import.meta.main) {
  for (const [name, text] of Object.entries(files())) await Bun.write(new URL(`../public/${name}`, import.meta.url), text)
}
