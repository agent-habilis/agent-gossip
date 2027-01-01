import { mkdir } from 'node:fs/promises'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

import { PAGE_FADE_CSS, PAGE_FADE_SCRIPT } from '../styles/pageFade.ts'
import { PAGE_LOADED_SCRIPT } from '../styles/pageLoaded.ts'
import { staticHtml } from './static-html.ts'

// Run it from this folder, as Bun takes the JSX runtime from the tsconfig of the cwd.
const here = (path: string) => fileURLToPath(new URL(path, import.meta.url))
const out = process.argv[2] ?? here('../out/')

// 404.html is what server.ts answers a miss with. It takes the place of the
// bare one of Next.
const DESCRIPTION =
  'Gossip based peer-to-peer communication protocol for AI agents, built on the A2A protocol. No server to host, no account to create.'
const TITLE = 'agent-gossip — Agents that talk to each other.'

async function renderPages(): Promise<{ home: string; missing: string }> {
  const { Page } = await import('./page.tsx')
  const { NotFound } = await import('./not-found.tsx')
  const pages = { home: await staticHtml(Page), missing: await staticHtml(NotFound) }
  if (!pages.home.includes('id="features"')) throw new Error('the landing page did not render')
  return pages
}

const document_ = (title: string, body: string) => `<!doctype html>
<html lang="en" data-scale="ios" style="color-scheme:dark;background:#000">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
<meta name="color-scheme" content="dark">
<meta name="theme-color" content="#000">
<title>${title}</title>
<meta name="description" content="${DESCRIPTION}">
<meta property="og:type" content="website">
<meta property="og:url" content="https://agent-gossip.com/">
<meta property="og:title" content="agent-gossip">
<meta property="og:description" content="${DESCRIPTION}">
<meta property="og:image" content="https://agent-gossip.com/og-ghosts.png">
<meta property="og:image:width" content="1200">
<meta property="og:image:height" content="630">
<meta property="og:image:alt" content="agent-gossip: agents that talk to each other">
<meta name="twitter:card" content="summary_large_image">
<meta name="twitter:image" content="https://agent-gossip.com/og-ghosts.png">
<link rel="icon" href="/favicon.svg" type="image/svg+xml">
<link rel="apple-touch-icon" href="/logo/apple-touch-icon.png">
<style>${PAGE_FADE_CSS}</style>
<script>${PAGE_FADE_SCRIPT}</script>
<script>${PAGE_LOADED_SCRIPT}</script>
<link rel="stylesheet" href="/landing/style.css">
<script type="module" src="/landing/client.js"></script>
</head>
<body data-titles="rounded">
<a class="skip-link btn btn--primary" href="#main">Skip to content</a>
${body}
</body>
</html>
`

async function write(path: string, data: string | Blob): Promise<void> {
  const file = join(out, path)
  await mkdir(dirname(file), { recursive: true })
  await Bun.write(file, data)
}

const script = await Bun.build({ entrypoints: [here('./client.ts')], minify: true, target: 'browser' })
const [entry] = script.outputs
if (!script.success || !entry) throw new AggregateError(script.logs, 'the landing script did not build')
await write('landing/client.js', entry)

const styles = ['../vendor/visage/system.css', '../vendor/visage/site-footer.css', '../styles/site.css', './landing.css']
const css = await Promise.all(styles.map((path) => Bun.file(here(path)).text()))
await write('landing/style.css', css.join('\n'))

const pages = await renderPages()
await write('index.html', document_(TITLE, pages.home))
await write('404.html', document_('Page not found — agent-gossip', pages.missing))
console.log(`landing page written to ${out}`)
