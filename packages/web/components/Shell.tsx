// The bar and the footer of the docs and the blog: the same markup and classes
// as landing/components/{site-bar,footer}.tsx, which are visage-dom.
import { DOCS, EXTERNAL, HOME, SIBLINGS } from '@/landing/links'
import { Search } from './Search'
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

function SideLink({ item }: { item: SideNavItem }) {
  return (
    <a className="pill" href={item.href} aria-current={item.current ? 'page' : undefined}>
      {item.label}
    </a>
  )
}

export function SideNav({ title, items, search }: { title: string; items: SideNavItem[]; search?: boolean }) {
  return (
    <div className="docs-side">
      {search && <Search />}
      <nav className="sidebar" aria-label={title}>
        <h2 className="eyebrow">{title}</h2>
        <ul>
          {items.map((item) => (
            <li key={item.href}>
              <SideLink item={item} />
            </li>
          ))}
        </ul>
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
