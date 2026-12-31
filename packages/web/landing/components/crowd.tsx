import { crowd, pair } from '../logo.ts'

// Both blink (landing.css), unless the reader asks for reduced motion.
export const Crowd = () => <div class="hero-crowd" innerHTML={crowd()}></div>
export const Pair = () => <div class="hero-pair" innerHTML={pair()}></div>
