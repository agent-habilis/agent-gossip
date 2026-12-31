import { notFound } from 'next/navigation'
import { importPage } from 'nextra/pages'

import { Search } from '@/components/Search'
import { SideNav, SiteFooter, SiteNav } from '@/components/Shell'
import { DOC_PAGES as PAGES, DOCS } from '@/landing/links'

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

  const items = PAGES.map((page) => ({ href: page.href, label: page.title, current: page.slug === current }))

  return (
    <div className="site">
      <SiteNav docsPage={PAGES[index]?.href ?? DOCS} />

      {/* The search field of a narrow screen, which has no side menu. */}
      <div className="page-search">
        <Search />
      </div>

      <div className="docs">
        <SideNav title="Docs" items={items} search />

        <main id="main" className="article" tabIndex={-1}>
          <article data-pagefind-body>
            <MDXContent {...props} />
          </article>

          <nav className="pager" aria-label="Pages">
            {prev ? (
              <a className="btn btn--lg" href={prev.href}>
                <span className="i i-arrow-left" aria-hidden="true" />
                {prev.title}
              </a>
            ) : (
              <span />
            )}
            {next && (
              <a className="btn btn--primary btn--lg" href={next.href}>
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
