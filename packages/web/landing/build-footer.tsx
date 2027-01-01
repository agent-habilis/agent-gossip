import { component } from 'visage-dom'

import { SiteFooter } from '../vendor/visage/site-footer.tsx'
import { staticHtml } from './static-html.ts'

// The docs and the blog are React and the footer is visage, so they get it as
// HTML (components/Shell.tsx). Run it from this folder, before `next`.
const Footer = component(function* Footer() {
  yield () => <SiteFooter site="agent-gossip" />
})

await Bun.write(new URL('../.generated/footer.html', import.meta.url), await staticHtml(Footer))
