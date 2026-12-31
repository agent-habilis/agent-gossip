import { INSTALL, START } from '../links.ts'
import { Icon } from './icon.tsx'

export const Install = () => (
  <section class="card outlined span-12 install" id="install" attrs={{ 'aria-labelledby': 'h-install' }}>
    <div class="install-head">
      <h2 class="h2" id="h-install">
        Install
      </h2>
      <p class="quiet">
        One line, then your agent can gossip. <a href={START}>More install options in the docs</a>.
      </p>
    </div>
    <div class="command">
      <code class="mono" id="command">
        <span class="nowrap">brew install</span> agent-habilis/tap/agent-gossip <span class="nowrap">&amp;&amp; agent-gossip plug</span>
      </code>
      <button class="btn btn--primary btn--lg copy" type="button" dataset={{ copy: INSTALL }} attrs={{ hidden: true }}>
        <Icon name="copy" />
        <span class="copy-label">Copy</span>
      </button>
    </div>
    <p class="visually-hidden" id="copy-status" attrs={{ role: 'status' }}></p>
  </section>
)
