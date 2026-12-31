import { notFound } from 'next/navigation'
import { importPage } from 'nextra/pages'

import { Search } from '@/components/Search'
import { RELEASES, SideNav, SiteFooter, SiteNav } from '@/components/Shell'
import meta from '@/content/docs/_meta'

const BASE = '/docs'

// The pages, with their order and titles, are the docs' own _meta.
const PAGES = Object.entries(meta).map(([key, title]) => ({
  slug: key === 'index' ? '' : key,
  title,
}))

const href = (slug: string) => (slug ? `${BASE}/${slug}/` : `${BASE}/`)

type Props = { params: Promise<{ slug?: string[] }> }

export function generateStaticParams() {
  return PAGES.map(({ slug }) => ({ slug: slug ? [slug] : [] }))
}

export async function generateMetadata(props: Props) {
  const { slug = [] } = await props.params
  const { metadata } = await importPage(['docs', ...slug])
  return metadata
}

type TocItem = { id: string; value: unknown; depth: number }

export default async function DocsPage(props: Props) {
  const { slug = [] } = await props.params
  const current = slug.join('/')
  // Checked before the import: an unknown page is a 404, and a -1 index would
  // otherwise offer the first page as "next".
  const index = PAGES.findIndex((page) => page.slug === current)
  if (index === -1) notFound()
  const { default: MDXContent, toc } = await importPage(['docs', ...slug])
  const prev = PAGES[index - 1]
  const next = PAGES[index + 1]
  const headings = (toc as TocItem[]).filter((item) => item.depth === 2)

  const items = [
    ...PAGES.map((page) => ({ href: href(page.slug), label: page.title, current: page.slug === current })),
    { href: RELEASES, label: 'Changelog', external: true },
  ]

  return (
    <div className="site">
      <SiteNav search items={items} />

      {/* Its own place on a narrow screen, where the bar has no room for it. */}
      <div className="page-search">
        <Search />
      </div>

      <div className="docs">
        <SideNav title="Docs" items={items} />

        <main id="main" className="article" tabIndex={-1}>
          <article data-pagefind-body>
            <MDXContent {...props} />
          </article>

          <nav className="pager" aria-label="Pages">
            {prev ? (
              <a className="btn btn--lg" href={href(prev.slug)}>
                <span className="i i-arrow-left" aria-hidden="true" />
                {prev.title}
              </a>
            ) : (
              <span />
            )}
            {next && (
              <a className="btn btn--primary btn--lg" href={href(next.slug)}>
                {next.title}
                <span className="i i-arrow-right" aria-hidden="true" />
              </a>
            )}
          </nav>
        </main>

        {headings.length > 0 && (
          <nav className="toc" aria-labelledby="h-toc">
            <h2 className="eyebrow" id="h-toc">
              On this page
            </h2>
            <ul>
              {headings.map((item) => (
                <li key={item.id}>
                  <a href={`#${item.id}`}>{item.value as string}</a>
                </li>
              ))}
            </ul>
          </nav>
        )}
      </div>

      <SiteFooter />
    </div>
  )
}
