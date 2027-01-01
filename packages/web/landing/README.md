# The landing page at `/`

`bun run build:landing` (from `web/`) writes `out/index.html` and `out/landing/`
and `out/404.html` into the static export; `bun run build` does it after
`next build`. `next dev` does not serve `/`: to see the whole site, run
`bun start` in `packages/`.

- `page.tsx` and `components/`: visage-dom components, rendered to static HTML by `build.tsx`.
- `build-footer.tsx`: writes the shared footer as HTML for the docs and the blog, which
  are React. `bun run build` and `bun run dev:next` run it first.
- `client.ts`: the whole script of the page (copy button, demo autoplay).
- `not-found.tsx`: the 404 page.
- `landing.css`: what only these two pages use. The shared identity is
  `../styles/site.css`, over `../vendor/visage/system.css`.
- `logo-source/`: `light/` and `dark/` hold the original vectors of the
  balloon, whose eyes `logo.ts` draws, `crowd/` the one that the hero repeats behind them, and `app-icon/` the 2 tiles with their
  glass effects. `bun landing/logo.ts` writes the SVG files in `../public/` from
  them, and `logo.ts` gives the hero its art.
- `og.html`, `touch-icon.html`: sources of `public/og-ghosts.png` (1200 x 630) and
  `public/logo/apple-touch-icon.png` (180 x 180). `bun landing/images.ts`
  shoots both with Chrome (`CHROME` names another binary).
