import { crowd, mascot } from '../logo.ts'

// Both blink (landing.css), unless the reader asks for reduced motion.
export const Crowd = () => <div class="hero-crowd" innerHTML={crowd()}></div>
export const Mascot = () => <div class="hero-mascot" innerHTML={mascot()}></div>
