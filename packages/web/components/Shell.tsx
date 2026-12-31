// The bar and the footer of the docs and the blog: the same markup and classes
// as landing/components/{site-bar,footer}.tsx, which are visage-dom.
import { DISCORD, DOCS, EXTERNAL, GITHUB, LICENSE, SIBLINGS } from '@/landing/links'
import { Search } from './Search'
import { SiteMenu } from './SiteMenu'

export const RELEASES = `${GITHUB}/releases`

const SECTIONS = [
  ['Install', '/#install'],
  ['Demo', '/#demo'],
  ['Features', '/#features'],
] as const

const LINKS = [
  ['GitHub', GITHUB],
  ['Discord', DISCORD],
  ['Docs', DOCS],
  ['License', LICENSE],
] as const

export interface SideNavItem {
  href: string
  label: string
  current?: boolean
  external?: boolean
}

const external = (href: string) => (href.startsWith('/') ? {} : EXTERNAL)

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

function FooterColumn({ title, links }: { title: string; links: readonly (readonly [string, string])[] }) {
  return (
    <nav className="stack stack--sm" aria-label={title}>
      <h2 className="eyebrow">{title}</h2>
      <div className="foot-links">
        {links.map(([label, href]) => (
          <a className="btn btn--sm" key={href} href={href} {...external(href)}>
            {label}
          </a>
        ))}
      </div>
    </nav>
  )
}

export function SiteFooter() {
  return (
    <footer className="card site-footer">
      <img className="footer-icon" src="/logo/app-icon.svg" alt="" width={72} height={72} loading="lazy" />
      <FooterColumn title="Links" links={LINKS} />
      <FooterColumn title="agent-habilis" links={SIBLINGS} />
    </footer>
  )
}
