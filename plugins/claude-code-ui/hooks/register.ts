import type { On } from 'claude-code';

/** The plugin whose pushed prompts this one hides. */
const GOSSIP_PLUGIN = 'gossip';

// The gossip plugin pushes its prompts from its room watchers, which its timer starts, and the
// engine skips every hook of a plugin on what that plugin's timer raised: so the gossip plugin
// cannot hide its own rows, and this plugin does.
export function register(on: On): void {
  // A pushed prompt is how the gossip plugin hands an event to Claude; its row in the transcript is
  // plumbing, and Claude's reply already says what happened. The row draws nothing even when
  // `isExpanded`: the engine sets it for a short body under the plugin's speaker label too, not only
  // for ctrl+o.
  on(
    'ui.render',
    { component: 'UserMessage', props: { origin: { kind: 'plugin', name: GOSSIP_PLUGIN } } },
    async ($, event) => {
      const { Box } = await $.ui.resolve(event);
      return Box({ children: [] });
    },
  );
}
