/** @jsxImportSource react */
import { Children, cloneElement, isValidElement, type ReactElement, type ReactNode } from 'react'

/**
 * The kinds of notice, `> [!NOTE]` in the Markdown, and their titles. Note: good
 * to know. Warning: the reader can give something away, lose something, or be
 * surprised. Danger: something is deleted, or cannot be undone.
 */
const NOTICES = new Map([
  ['NOTE', 'Note'],
  ['WARNING', 'Warning'],
  ['DANGER', 'Danger'],
])

/** A quote that starts with the mark of a notice is a notice. */
export function Blockquote({ children }: { children?: ReactNode }) {
  const [first, ...rest] = Children.toArray(children).filter(isValidElement) as ReactElement<{ children?: ReactNode }>[]
  const [start, ...words] = Children.toArray(first?.props.children)
  const [mark, kind] = (typeof start === 'string' && /^\[!(\w+)\]\s*/.exec(start)) || []
  if (!first || typeof start !== 'string' || !mark || !kind) return <blockquote>{children}</blockquote>

  const title = NOTICES.get(kind)
  if (!title) throw new Error(`No notice is of the kind ${kind}`)
  return (
    <div className={`callout callout--${kind.toLowerCase()}`} role="note">
      <p className="callout-title">{title}</p>
      {cloneElement(first, {}, start.slice(mark.length), ...words)}
      {rest}
    </div>
  )
}
