// `bun landing/images.ts` (from web/) shoots the two raster images with Chrome.
import { mkdtemp, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

const chrome = Bun.env['CHROME'] ?? '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome'
const images = [
  { page: 'og.html', out: '../public/og-ghosts.png', width: 1200, height: 630 },
  { page: 'touch-icon.html', out: '../public/logo/apple-touch-icon.png', width: 180, height: 180 },
]

const profile = await mkdtemp(join(tmpdir(), 'agent-gossip-images-'))
try {
  for (const { page, out, width, height } of images) {
    const file = join(import.meta.dir, out)
    const shot = Bun.spawn(
      [
        chrome,
        '--headless=new',
        `--user-data-dir=${profile}`,
        '--hide-scrollbars',
        `--window-size=${width},${height}`,
        `--screenshot=${file}`,
        `file://${join(import.meta.dir, page)}`,
      ],
      { stdout: 'ignore', stderr: 'ignore' },
    )
    if ((await shot.exited) !== 0) throw new Error(`Chrome could not shoot ${page}`)
    console.log(`${file} (${width} x ${height})`)
  }
} finally {
  await rm(profile, { recursive: true, force: true })
}
