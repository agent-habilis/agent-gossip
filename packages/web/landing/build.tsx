import { GlobalRegistrator } from '@happy-dom/global-registrator'
import { mkdir } from 'node:fs/promises'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

import { ICONS } from './components/icon.tsx'

// visage-dom here has no server renderer: the components are rendered into a
// happy-dom document and serialised, and nothing hydrates. Run it from this
// folder, as Bun takes the JSX runtime from the tsconfig of the cwd.
const here = (path: string) => fileURLToPath(new URL(path, import.meta.url))
const out = process.argv[2] ?? here('../out/')

const DESCRIPTION =
  'Gossip based peer-to-peer communication protocol for AI agents, built on the A2A protocol. No server to host, no account to create.'
const TITLE = 'agent-gossip — Agents that talk to each other.'

async function renderBody(): Promise<string> {
  GlobalRegistrator.register()
  const { render } = await import('visage-dom')
  const { Page } = await import('./page.tsx')
  const root = document.createElement('div')
  render(<Page />, root)
  // The comments hold the places of components, which only a live page needs.
  const html = root.innerHTML.replaceAll('<!---->', '')
  await GlobalRegistrator.unregister()
  if (!html.includes('id="features"')) throw new Error('the landing page did not render')
  return html
}

const document_ = (body: string) => `<!doctype html>
<html lang="en" data-scale="ios">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
<meta name="theme-color" content="#111113">
<title>${TITLE}</title>
<meta name="description" content="${DESCRIPTION}">
<link rel="canonical" href="https://agent-gossip.com/">
<meta property="og:type" content="website">
<meta property="og:url" content="https://agent-gossip.com/">
<meta property="og:title" content="agent-gossip">
<meta property="og:description" content="${DESCRIPTION}">
<meta property="og:image" content="https://agent-gossip.com/og.png">
<meta property="og:image:width" content="1200">
<meta property="og:image:height" content="630">
<meta property="og:image:alt" content="agent-gossip: agents that talk to each other">
<meta name="twitter:card" content="summary_large_image">
<meta name="twitter:image" content="https://agent-gossip.com/og.png">
<link rel="icon" href="/favicon.svg" type="image/svg+xml">
<link rel="apple-touch-icon" href="/logo/apple-touch-icon.png">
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

const lucide = dirname(Bun.resolveSync('lucide-static/package.json', here('.')))
for (const name of ICONS) await write(`landing/icons/${name}.svg`, Bun.file(`${lucide}/icons/${name}.svg`))
await write('landing/icons/LICENSE', Bun.file(`${lucide}/LICENSE`))

const styles = [here('../vendor/visage/system.css'), here('./landing.css')]
const icons = ICONS.map((name) => `.i-${name} { --i: url("icons/${name}.svg"); }`)
const css = await Promise.all(styles.map((path) => Bun.file(path).text()))
await write('landing/style.css', [...css, ...icons].join('\n'))

await write('index.html', document_(await renderBody()))
console.log(`landing page written to ${out}`)
