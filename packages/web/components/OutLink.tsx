/** @jsxImportSource react */
// Named here, as `bun test` from packages/ takes the JSX runtime from the tsconfig there.
import { EXTERNAL } from '@/landing/links'

/** A row of a menu that leaves the site, so it is never the open page. */
export function OutLink({ href, label }: { href: string; label: string }) {
  return (
    <a className="pill" href={href} {...EXTERNAL}>
      {label}
      <span className="i i-arrow-up-right" aria-hidden="true" />
    </a>
  )
}
