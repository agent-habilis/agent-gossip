// The bar and the footer of the docs and the blog. The bar has the same markup
// and classes as landing/components/site-bar.tsx, which is visage-dom.
import { readFileSync } from 'node:fs'
import { join } from 'node:path'

import { DOCS, HOME } from '@/landing/links'
import { Search } from './Search'
import { SideList } from './SideList'
import { SiteMenu } from './SiteMenu'

export interface SideNavItem {
  href: string
  label: string
  current?: boolean
}

/** `docsPage` is the address of the open page of the docs, if one is: only there has the bar a menu. */
export function SiteNav({ docsPage }: { docsPage?: string }) {
  return (
    <header className="sitebar">
      <nav className="sitebar-box" aria-label="Main">
        <a className="sitebar-name" href={HOME}>
          <img className="brand-mark" src="/logo/mark.svg" alt="" width={36} height={34} />
          <span>agent-gossip</span>
        </a>
        <a className="pill" href={HOME}>
          Home
        </a>
        <a className="pill" href={DOCS} aria-current={docsPage ? (docsPage === DOCS ? 'page' : 'true') : undefined}>
          Docs
        </a>
        {docsPage && <SiteMenu page={docsPage} />}
      </nav>
    </header>
  )
}

export function SideNav({ title, items, search }: { title: string; items: SideNavItem[]; search?: boolean }) {
  return (
    <div className="docs-side">
      {search && <Search />}
      <SideList title={title} items={items} />
    </div>
  )
}

const FOOTER = readFileSync(join(process.cwd(), '.generated/footer.html'), 'utf8')

/** The footer of visage, drawn by landing/build-footer.tsx. The box that React needs around it takes no part in the layout. */
export function SiteFooter() {
  return <div style={{ display: 'contents' }} dangerouslySetInnerHTML={{ __html: FOOTER }} />
}
