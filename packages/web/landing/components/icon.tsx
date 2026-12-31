/** A Lucide symbol, drawn as a mask so it takes the text colour (styles/site.css). */
export type IconName =
  | 'network'
  | 'lock'
  | 'key-round'
  | 'trending-up'
  | 'database'
  | 'map-pin'
  | 'plug'
  | 'brain'
  | 'puzzle'
  | 'monitor-smartphone'
  | 'copy'
  | 'check'
  | 'arrow-right' | 'arrow-up-right'

export const Icon = (props: { name: IconName }) => <span class={`i i-${props.name}`} attrs={{ 'aria-hidden': 'true' }}></span>
