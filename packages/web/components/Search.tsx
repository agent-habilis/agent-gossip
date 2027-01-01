'use client'
import { useEffect, useRef, useState } from 'react'

interface Hit {
  url: string
  title: string
  excerpt: string
}

interface Pagefind {
  search: (query: string) => Promise<{ results: { data: () => Promise<{ url: string; excerpt: string; meta: { title?: string } }> }[] }>
}

let loading: Promise<Pagefind> | undefined

// Loaded on first use, from the export's /_pagefind/: the URL is resolved by
// the browser, not the bundler. `next dev` has no index, so this rejects there.
function pagefind(): Promise<Pagefind> {
  loading ??= import(/* webpackIgnore: true */ /* turbopackIgnore: true */ '/_pagefind/pagefind.js' as string)
  return loading
}

export function Search() {
  const [query, setQuery] = useState('')
  // With the query they answer: until the next answer comes, the list shows the last one.
  const [found, setFound] = useState<{ query: string; hits: Hit[] | 'error' }>()
  const [open, setOpen] = useState(false)
  const root = useRef<HTMLDivElement>(null)
  const input = useRef<HTMLInputElement>(null)

  useEffect(() => {
    if (!query.trim()) return
    let stale = false
    const timer = setTimeout(async () => {
      try {
        const { results } = await (await pagefind()).search(query)
        const data = await Promise.all(results.slice(0, 8).map((result) => result.data()))
        const hits = data.map((item) => ({ url: item.url, title: item.meta.title ?? item.url, excerpt: item.excerpt }))
        if (!stale) setFound({ query, hits })
      } catch {
        if (!stale) setFound({ query, hits: 'error' })
      }
    }, 150)
    return () => {
      stale = true
      clearTimeout(timer)
    }
  }, [query])

  // Close on a press outside, not on blur: a click on a result must land first,
  // and some browsers (Safari) give a clicked link no focus at all.
  useEffect(() => {
    if (!open) return
    const close = (event: PointerEvent) => !root.current?.contains(event.target as Node) && setOpen(false)
    document.addEventListener('pointerdown', close)
    return () => document.removeEventListener('pointerdown', close)
  }, [open])

  return (
    <div
      className="docs-search"
      ref={root}
      onKeyDown={(event) => {
        if (event.key !== 'Escape' || !open) return
        // In this order: the focus handler opens the list, and the last call wins.
        input.current?.focus()
        setOpen(false)
      }}
      // A null target is a click that gave no focus (Safari): the pointer handler has it.
      onBlur={(event) => event.relatedTarget && !event.currentTarget.contains(event.relatedTarget) && setOpen(false)}
    >
      <label className="field field--block">
        <span className="i i-search" aria-hidden="true" />
        <input
          ref={input}
          type="search"
          placeholder="Search docs"
          aria-label="Search docs"
          value={query}
          onChange={(event) => {
            setQuery(event.target.value)
            setOpen(true)
          }}
          onFocus={() => setOpen(true)}
        />
        {/* Our own clear button, as the browser's differs in each one. */}
        {query && (
          <button
            type="button"
            className="icon-btn"
            aria-label="Clear search"
            onClick={() => {
              setQuery('')
              input.current?.focus()
            }}
          >
            <span className="i i-x" aria-hidden="true" />
          </button>
        )}
      </label>
      <p className="visually-hidden" role="status">
        {open && found?.query === query && found.hits !== 'error' ? `${found.hits.length} results` : ''}
      </p>
      {open && query.trim() && found && (
        <div className="search-results">
          {found.hits === 'error' ? (
            <p>Search works on the built site.</p>
          ) : found.hits.length === 0 ? (
            <p>No results.</p>
          ) : (
            <ul>
              {found.hits.map((hit) => (
                <li key={hit.url}>
                  <a href={hit.url}>{hit.title}</a>
                  {/* Pagefind's own excerpt, from our own index: text with <mark>. */}
                  <p dangerouslySetInnerHTML={{ __html: hit.excerpt }} />
                </li>
              ))}
            </ul>
          )}
        </div>
      )}
    </div>
  )
}
