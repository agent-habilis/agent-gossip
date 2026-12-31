import { tag } from 'visage-dom'

import { BACK, DOTS, EYES, FRONT, INK } from '../logo.ts'

type Tag = ReturnType<typeof tag>

/** Centre, size and mirroring of each balloon behind the pair. */
const CROWD = [
  { x: 600, y: 90, scale: 1, flip: false },
  { x: 180, y: 240, scale: 0.95, flip: true },
  { x: 1085, y: 150, scale: 0.85, flip: false },
  { x: 30, y: 640, scale: 0.8, flip: false },
  { x: 1140, y: 640, scale: 0.8, flip: true },
  { x: 130, y: 1070, scale: 0.95, flip: true },
  { x: 620, y: 1120, scale: 1, flip: false },
  { x: 1020, y: 960, scale: 1.05, flip: false },
] as const

// visage-dom types its JSX for HTML tags only: SVG goes through factories.
const [svg, g, path, rect, circle] = ['svg', 'g', 'path', 'rect', 'circle'].map((name) => tag(name)) as [Tag, Tag, Tag, Tag, Tag]

const eye = (x: number, y: number, width: number, height: number, fill?: string) =>
  rect({ class: fill ? undefined : 'crowd-eye', attrs: { x, y, width, height, rx: width / 2, fill } })

export const Crowd = () =>
  svg(
    { class: 'crowd', attrs: { viewBox: '0 0 1200 1200', 'aria-hidden': 'true', focusable: 'false', preserveAspectRatio: 'xMidYMid meet' } },
    CROWD.map((peer, index) =>
      g(
        { attrs: { transform: `translate(${peer.x} ${peer.y}) scale(${peer.flip ? -peer.scale : peer.scale} ${peer.scale})` } },
        path({ class: 'crowd-body', attrs: { d: BACK, transform: 'translate(-814 -423)' } }),
        g({ class: 'eyes', style: { '--blink-delay': `${(index * 1.7) % 6}s` } }, eye(-62, -40, 40, 74), eye(22, -40, 40, 74)),
      ),
    ),
    g(
      { class: 'pair' },
      path({ class: 'pair-back', attrs: { d: BACK } }),
      g({ class: 'eyes', style: { '--blink-delay': '0.4s' } }, EYES.map((x) => eye(x, 362, 44, 81, INK))),
      path({ class: 'pair-front', attrs: { d: FRONT } }),
      DOTS.map((x, index) => circle({ class: 'dot-typing', style: { '--dot': String(index) }, attrs: { cx: x, cy: 664, r: 38, fill: INK } })),
    ),
  )
