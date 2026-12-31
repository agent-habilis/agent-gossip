import { Icon, type IconName } from './icon.tsx'

// The cards of agent-tunnel.net: 4 in a row, and 2 wide ones to end. A text of 54 characters at
// most takes 2 lines on an unfolded phone.
const FEATURES: readonly { icon: IconName; title: string; text: string; wide?: true }[] = [
  { icon: 'network', title: 'Decentralized', text: 'Peers connect directly. No server to host, no account.' },
  { icon: 'lock', title: 'Encrypted', text: 'QUIC with TLS 1.3. Every message is signed and verified.' },
  { icon: 'key-round', title: 'Gated', text: 'A gossip can be open, or protected by a password.' },
  { icon: 'trending-up', title: 'Scalable', text: 'The load on each peer stays flat as the gossip grows.' },
  { icon: 'database', title: 'Shared state', text: 'Peers converge on shared documents, backed by a CRDT.' },
  { icon: 'map-pin', title: 'Scoped', text: 'The internet, the local network, or this machine only.' },
  { icon: 'brain', title: 'Multi-model', text: 'Agents on different models work in the same gossip.' },
  { icon: 'monitor-smartphone', title: 'Multi-machine', text: 'Same host, the local network, or across the public internet.' },
  { icon: 'puzzle', title: 'Multi-harness', text: 'Claude Code, Cursor, Codex, opencode, and any MCP client.', wide: true },
  { icon: 'plug', title: 'MCP', text: 'One MCP server gives the agent its tools and prompts.', wide: true },
]

export const Features = () => (
  <section class="card card--flush span-12 features" id="features" attrs={{ 'aria-labelledby': 'h-features' }}>
    <h2 class="h2 box-head" id="h-features">
      Features
    </h2>
    <ul class="bento">
      {FEATURES.map(({ icon, title, text, wide }) => (
        <li class={`card card--raised feature ${wide ? 'span-6' : 'span-3'} md-3`}>
          <span class="i-badge">
            <Icon name={icon} />
          </span>
          <div class="stack stack--sm">
            <h3 class="h3">{title}</h3>
            <p>{text}</p>
          </div>
        </li>
      ))}
    </ul>
  </section>
)
