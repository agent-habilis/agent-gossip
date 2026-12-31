// `bun landing/logo.ts` writes the SVG files under public/.
export const FRONT =
  'M483 397C669 397 820 518 820 667C820 816 669 937 483 937C458 937 435 935 412 932C360 968 285 990 212 990C197 990 194 980 204 972C232 943 244 905 243 872C243 864 240 860 234 855C179 806 146 740 146 667C146 518 297 397 483 397Z'
export const BACK =
  'M814 215C957 215 1073 308 1073 423C1073 481 1046 531 1002 571C996 576 995 582 996 590C998 620 1010 645 1028 660C1036 667 1032 672 1022 672C965 668 912 652 870 626C852 630 833 631 814 631C671 631 555 538 555 423C555 308 671 215 814 215Z'
export const TILE =
  'M600 0C1080 0 1200 120 1200 600C1200 1080 1080 1200 600 1200C120 1200 0 1080 0 600C0 120 120 0 600 0Z'
export const INK = '#1c1c1f'
export const DOTS = [348, 482, 617] as const
export const EYES = [752, 862] as const

type Stops = readonly [string, string]

const gradient = (id: string, [from, to]: Stops) =>
  `<linearGradient id="${id}" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="${from}"/><stop offset="1" stop-color="${to}"/></linearGradient>`

const svg = (viewBox: string, body: string) =>
  `<svg xmlns="http://www.w3.org/2000/svg" viewBox="${viewBox}" role="img" aria-label="agent-gossip">${body}</svg>\n`

function balloons(front: string, back: string, filter = ''): string {
  const eyes = EYES.map((x) => `<rect x="${x}" y="362" width="44" height="81" rx="22"/>`).join('')
  const dots = DOTS.map((x) => `<circle cx="${x}" cy="664" r="38"/>`).join('')
  return `<path fill="${back}" d="${BACK}"${filter}/><g fill="${INK}">${eyes}</g><path fill="${front}" d="${FRONT}"${filter}/><g fill="${INK}">${dots}</g>`
}

function icon(tile: Stops, front: Stops, back: Stops, shadow: number): string {
  const filter = `<filter id="s" x="-20%" y="-20%" width="140%" height="150%"><feDropShadow dx="0" dy="14" stdDeviation="22" flood-opacity="${shadow}"/></filter>`
  const defs = `<defs>${gradient('t', tile)}${gradient('f', front)}${gradient('b', back)}${filter}</defs>`
  return svg('0 0 1200 1200', `${defs}<path fill="url(#t)" d="${TILE}"/>${balloons('url(#f)', 'url(#b)', ' filter="url(#s)"')}`)
}

// At 16 px the pair is drawn heavier, edge to edge, so the dots survive. The
// dark tile holds its contrast on a light and on a dark tab bar.
const FAVICON = svg(
  '0 0 64 64',
  '<rect width="64" height="64" rx="15" fill="#1c1c1f"/>' +
    '<g fill="#b27b02"><ellipse cx="43" cy="21" rx="17" ry="14"/><path d="M50 30l8 9-15-4z"/></g>' +
    '<g fill="#ffd000"><ellipse cx="29" cy="37" rx="26" ry="20"/><path d="M12 48L8 60l19-5z"/></g>' +
    `<g fill="${INK}"><circle cx="17" cy="37" r="4.5"/><circle cx="29" cy="37" r="4.5"/><circle cx="41" cy="37" r="4.5"/></g>`,
)

export const FILES: Record<string, string> = {
  'logo/app-icon.svg': icon(['#ffd700', '#ffcc00'], ['#ffffff', '#fff6dc'], ['#fff2bd', '#ffe88c'], 0.16),
  'logo/app-icon-dark.svg': icon(['#302f34', '#121214'], ['#ffd700', '#ffcc00'], ['#c78a02', '#9a6603'], 0.4),
  // No tile. The 2 colours part the balloons on a dark or a light ground.
  'logo/mark.svg': svg('140 205 940 795', balloons('#ffd000', '#b27b02')),
  'favicon.svg': FAVICON,
}

if (import.meta.main) {
  for (const [name, text] of Object.entries(FILES)) await Bun.write(new URL(`../public/${name}`, import.meta.url), text)
}
