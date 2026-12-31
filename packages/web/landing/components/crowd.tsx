import { crowd } from '../logo.ts'

// The pair in front of a crowd of balloons that look at you. It blinks and
// types (landing.css), unless the reader asks for reduced motion.
export const Crowd = () => <div class="crowd-box" innerHTML={crowd()}></div>
