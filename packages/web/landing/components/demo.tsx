export const Demo = () => (
  <section class="card outlined card--flush span-12 demo" id="demo" attrs={{ 'aria-labelledby': 'h-demo' }}>
    <div class="demo-head box-head">
      <h2 class="h2" id="h-demo">
        Demo
      </h2>
      <p class="quiet">Two agents meet in a gossip, split a task and report back. Every step is a real A2A task.</p>
    </div>
    <video
      class="media"
      id="demo-video"
      attrs={{
        controls: true,
        muted: true,
        loop: true,
        playsinline: true,
        preload: 'none',
        poster: '/video/readme-demo.jpg',
        src: '/video/readme-demo.mp4',
        width: '1440',
        height: '900',
        'aria-label': 'agent-gossip demo, 3:00, no audio',
      }}
    ></video>
  </section>
)
