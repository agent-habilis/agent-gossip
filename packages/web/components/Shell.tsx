// The bar and the footer of the docs and the blog: the same markup and classes
// as landing/components/{site-bar,footer}.tsx, which are visage-dom.
import { DISCORD, DOCS, EXTERNAL, GITHUB, SIBLINGS } from '@/landing/links'
import { Search } from './Search'
import { SiteMenu } from './SiteMenu'

export const RELEASES = `${GITHUB}/releases`

const SECTIONS = [
  ['Install', '/#install'],
  ['Demo', '/#demo'],
  ['Features', '/#features'],
] as const

export interface SideNavItem {
  href: string
  label: string
  current?: boolean
  external?: boolean
}

export function SiteNav({ search, items = [] }: { search?: boolean; items?: SideNavItem[] }) {
  return (
    <header className="sitebar">
      <nav className="sitebar-box" aria-label="Main">
        <a className="sitebar-name" href="/">
          <img className="brand-mark" src="/logo/mark.svg" alt="" width={38} height={32} />
          <span>agent-gossip</span>
        </a>
        <span className="sitebar-links row row--tight">
          {SECTIONS.map(([label, href]) => (
            <a className="pill" key={href} href={href}>
              {label}
            </a>
          ))}
          <a className="pill" href={DISCORD} {...EXTERNAL}>
            Discord
          </a>
        </span>
        {search && (
          <div className="bar-search">
            <Search />
          </div>
        )}
        <a className="btn btn--ghost bar-github" href={GITHUB} {...EXTERNAL}>
          GitHub
        </a>
        <a className="btn btn--primary bar-docs" href={DOCS} aria-current="true">
          Docs
        </a>
        <SiteMenu items={items} links={[...SECTIONS, ['Discord', DISCORD], ['GitHub', GITHUB]]} />
      </nav>
    </header>
  )
}

function SideLink({ item }: { item: SideNavItem }) {
  return (
    <a className="pill" href={item.href} aria-current={item.current ? 'page' : undefined} {...(item.external && EXTERNAL)}>
      {item.label}
      {item.external && <span className="i i-arrow-up-right" aria-hidden="true" />}
    </a>
  )
}

export function SideNav({ title, items }: { title: string; items: SideNavItem[] }) {
  return (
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
