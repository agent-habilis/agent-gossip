import { Stack, Text } from 'moonspace-dom'
import type { Child } from 'visage-dom'

import { AgentBadge } from '../AgentBadge/index.tsx'

/**
 * App chrome: the site's capsule bar on the sunken page background, with the
 * content surface below it on `bg`.
 */
export function Chrome({
  crumb,
  actions,
  children,
}: {
  /** The view. Omitted on the front door, where the brand stands alone. */
  crumb?: Child
  actions?: Child
  children: Child
}) {
  // Out of a room in a new tab: a click must not drop the gossip.
  const away = actions ? { target: '_blank', rel: 'noopener' } : {}

  return (
    <div class={actions ? 'app app--room' : 'app'}>
      {/*
        One row, and only ever one row: the transcript below must not shift
        when the actions change width. `minmax(0, …)` on the leading rail lets
        the crumb be the thing that gives on a narrow window.
      */}
      <header class="app-bar">
        <Stack direction="row" gap={1} align="center">
          <a class="app-brand" href="/" {...away} attrs={{ 'aria-label': 'agent-gossip home' }}>
            <img src="/logo/mascot.svg" alt="" />
            <span>agent-gossip</span>
          </a>
          {crumb ? (
            <>
              <Text color="fgSubtle">/</Text>
              <div class="app-crumb">{crumb}</div>
            </>
          ) : null}
        </Stack>
        {/*
          The badge sits with the actions on every page, not just a room: an
          agent can drive the front door too, and a tab that showed no sign of
          it there would be the one place the evidence went missing.
        */}
        <Stack direction="row" gap={2} align="center" justify="end">
          <AgentBadge />
          {actions}
          <a class="app-link" href="/docs/" {...away}>
            docs
          </a>
        </Stack>
      </header>

      <main class="app-surface">{children}</main>
    </div>
  )
}
