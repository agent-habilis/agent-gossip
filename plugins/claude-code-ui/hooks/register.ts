import type { On } from 'claude-code';
import { compactPushPrompt } from './prompt-summary';

/** The plugin whose pushed prompts this one draws. */
const GOSSIP_PLUGIN = 'gossip';

// The gossip plugin pushes its prompts from its room watchers, which its timer starts, and the
// engine skips every hook of a plugin on what that plugin's timer raised: so the gossip plugin
// cannot draw its own rows, and this plugin does.
export function register(on: On): void {
  // A pushed prompt is how the gossip plugin hands an event to Claude: collapsed, its row is a dim
  // summary with the hint a long tool result carries, and ctrl+o shows the prompt as the model read it.
  on(
    'ui.render',
    { component: 'UserMessage', props: { origin: { kind: 'plugin', name: GOSSIP_PLUGIN } } },
    async ($, event, next) => {
      const { text, isExpanded } = event.props;
      if (isExpanded) return next(event);
      const { Box, Text } = $.ui.resolve(event);
      return Box({
        flexDirection: 'column',
        children: [
          Text({ dimColor: true, children: [compactPushPrompt(text)] }),
          // The engine tells a hook no key of its own bindings, so the hint names the default.
          Text({ dimColor: true, children: ['(ctrl+o to expand)'] }),
        ],
      });
    },
  );
}
