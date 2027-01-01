import { Children, isValidElement, type ReactNode } from 'react'

const HEADINGS = new Set<unknown>(['h2', 'h3', 'h4'])

/**
 * Each heading starts a step. Nextra's own Steps leaves headings and text side by
 * side, and then no element is as tall as a step, to draw the line down to the next.
 */
export function Steps({ children }: { children: ReactNode }) {
  const steps: ReactNode[][] = []
  for (const child of Children.toArray(children)) {
    if (isValidElement(child) && HEADINGS.has(child.type)) steps.push([child])
    else steps.at(-1)?.push(child)
  }
  // Safari does not say "list" for one without markers, unless the role is there.
  return (
    <ol className="connected-steps" role="list">
      {steps.map((step, index) => (
        <li key={index}>{step}</li>
      ))}
    </ol>
  )
}
