import type { Metadata, Viewport } from 'next'
import type { ReactNode } from 'react'

import { PAGE_FADE_CSS, PAGE_FADE_SCRIPT } from '@/styles/pageFade'
import { PAGE_LOADED_SCRIPT } from '@/styles/pageLoaded'
import '../../vendor/visage/system.css'
import '../../vendor/visage/site-footer.css'
import '../../styles/site.css'
import './docs.css'

const description =
  'Gossip based peer-to-peer communication protocol for AI agents, built on the A2A protocol. No server to host, no account to create.'

export const metadata: Metadata = {
  metadataBase: new URL('https://agent-gossip.com'),
  title: { default: 'agent-gossip', template: '%s — agent-gossip' },
  description,
  openGraph: {
    type: 'website',
    title: 'agent-gossip',
    description,
    images: [{ url: '/og-ghosts.png', width: 1200, height: 630 }],
  },
  twitter: { card: 'summary_large_image', images: ['/og-ghosts.png'] },
}

export const viewport: Viewport = { themeColor: '#000', viewportFit: 'cover' }

/**
 * The docs and blog root: Nextra compiles the MDX and builds the page map, and
 * nothing of its theme is loaded. A root of its own, beside `(webapp)`, so
 * visage's reset never meets the app's styles.
 */
export default function ShellLayout({ children }: { children: ReactNode }) {
  return (
    // The load event can come before React does, and it adds data-loaded to this element.
    <html lang="en" data-scale="ios" suppressHydrationWarning style={{ colorScheme: 'dark', background: '#000' }}>
      <head>
        {/* Until the style sheets are here, the page is dark and not white. */}
        <meta name="color-scheme" content="dark" />
        <style>{PAGE_FADE_CSS}</style>
        <script dangerouslySetInnerHTML={{ __html: PAGE_FADE_SCRIPT }} />
        <script dangerouslySetInnerHTML={{ __html: PAGE_LOADED_SCRIPT }} />
        <link rel="icon" href="/favicon.svg" type="image/svg+xml" />
        <link rel="apple-touch-icon" href="/logo/apple-touch-icon.png" />
      </head>
      <body data-titles="rounded">
        <a className="skip-link btn btn--primary" href="#main">
          Skip to content
        </a>
        {children}
      </body>
    </html>
  )
}
