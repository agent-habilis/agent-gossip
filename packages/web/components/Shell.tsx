/** @jsxImportSource react */
// The bar and the footer of the docs and the blog: the same markup and classes
// as landing/components/{site-bar,footer}.tsx, which are visage-dom.
import { DOC_LINKS, DOCS, EXTERNAL, HOME, SIBLINGS } from '@/landing/links'
import { OutLink } from './OutLink'
import { Search } from './Search'
import { SiteMenu } from './SiteMenu'

export interface SideNavItem {
  href: string
  label: string
  current?: boolean
}

/** `docsPage` is the address of the open page of the docs, if one is. */
export function SiteNav({ docsPage }: { docsPage?: string }) {
  return (
    <header className="sitebar">
      <nav className="sitebar-box" aria-label="Main">
        <a className="sitebar-name" href={HOME}>
          <img className="brand-mark" src="/logo/mark.svg" alt="" width={38} height={32} />
          <span>agent-gossip</span>
        </a>
        <a className="pill" href={HOME}>
          Home
        </a>
        <a className="pill" href={DOCS} aria-current={docsPage ? (docsPage === DOCS ? 'page' : 'true') : undefined}>
          Docs
        </a>
        <SiteMenu page={docsPage} />
      </nav>
    </header>
  )
}

function SideLink({ item }: { item: SideNavItem }) {
  return (
    <a className="pill" href={item.href} aria-current={item.current ? 'page' : undefined}>
      {item.label}
    </a>
  )
}

/** `docs` adds what only the docs have: the search, and the outside links. */
export function SideNav({ title, items, docs }: { title: string; items: SideNavItem[]; docs?: boolean }) {
  return (
    <div className="docs-side">
      {docs && <Search />}
      <nav className="sidebar" aria-label={title}>
        <h2 className="eyebrow">{title}</h2>
        <ul>
          {items.map((item) => (
            <li key={item.href}>
              <SideLink item={item} />
            </li>
          ))}
        </ul>
        {docs && (
          <>
            <h2 className="eyebrow">Links</h2>
            <ul>
              {DOC_LINKS.map(([label, href]) => (
                <li key={href}>
                  <OutLink href={href} label={label} />
                </li>
              ))}
            </ul>
          </>
        )}
      </nav>
    </div>
  )
}

export function SiteFooter() {
  return (
    <footer className="card row row--wrap row--between site-footer">
      <a className="row habilis-link" href="https://agent-habilis.com" {...EXTERNAL}>
        <img className="habilis-logo" src="/logo/agent-habilis.svg" alt="" />
        <span className="stack stack--tight">
          <span className="strong">agent-habilis</span>
          <span className="label quiet">primitives for agents</span>
        </span>
      </a>
      <nav className="foot-links" aria-label="agent-habilis">
        {SIBLINGS.map(([name, href]) => (
          <a className="btn btn--sm" key={href} href={href} {...EXTERNAL}>
            {name}
          </a>
        ))}
      </nav>
    </footer>
  )
}
