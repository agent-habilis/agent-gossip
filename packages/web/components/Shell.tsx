// The bar and the footer of the docs and the blog: the same markup and classes
// as landing/components/{site-bar,footer}.tsx, which are visage-dom. The links of
// this bar are its own: a reader of the docs is past the sections of the landing page.
import { DISCORD, DOCS, EXTERNAL, GITHUB, SIBLINGS } from '@/landing/links'
import { Search } from './Search'
import { SiteMenu } from './SiteMenu'

/** The links of the bar that leave the site. */
const OUTSIDE = [
  ['Changelog', `${GITHUB}/releases`],
  ['Discord', DISCORD],
  ['GitHub', GITHUB],
] as const

export interface SideNavItem {
  href: string
  label: string
  current?: boolean
}

export function SiteNav({ items = [], inDocs }: { items?: SideNavItem[]; inDocs?: boolean }) {
  return (
    <header className="sitebar">
      <nav className="sitebar-box" aria-label="Main">
        <a className="sitebar-name" href="/">
          <img className="brand-mark" src="/logo/mark.svg" alt="" width={38} height={32} />
          <span>agent-gossip</span>
        </a>
        <span className="sitebar-links row row--tight">
          <a className="pill" href={DOCS} aria-current={inDocs ? 'true' : undefined}>
            Docs
          </a>
          {OUTSIDE.map(([label, href]) => (
            <a className="pill" key={href} href={href} {...EXTERNAL}>
              {label}
            </a>
          ))}
        </span>
        <SiteMenu items={items} links={[...(inDocs ? [] : [['Docs', DOCS] as const]), ...OUTSIDE]} />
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
