export const ICONS = [
  'network',
  'lock',
  'key-round',
  'trending-up',
  'database',
  'map-pin',
  'plug',
  'brain',
  'puzzle',
  'monitor-smartphone',
  'copy',
  'check',
  'arrow-up-right',
] as const

export type IconName = (typeof ICONS)[number]

export const Icon = (props: { name: IconName }) => <span class={`i i-${props.name}`} attrs={{ 'aria-hidden': 'true' }}></span>
