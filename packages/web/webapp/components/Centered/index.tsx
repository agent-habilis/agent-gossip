import type { Child } from 'visage-dom'

/** Fills the remaining column and centres its child in both axes. A child that is too tall scrolls. */
export function Centered({ children }: { children: Child }) {
  return (
    <div
      style={{
        flex: 1,
        minHeight: 0,
        overflowY: 'auto',
        display: 'flex',
        // `safe`: without it the top of a child that is too tall is out of reach of the scroll.
        alignItems: 'safe center',
        justifyContent: 'center',
        padding: '2ch',
      }}
    >
      {children}
    </div>
  )
}
