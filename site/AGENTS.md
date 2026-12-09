# Site rules

## Context

Read the root [AGENTS.md](../AGENTS.md), [PRODUCT.md](../PRODUCT.md), and [DESIGN.md](../DESIGN.md) before changing the site. Follow the Bans in `DESIGN.md`. The site is a static Astro site with no UI framework, content collections, Tailwind, or i18n.

## Development

Run `npm ci` once. Start the dev server in background mode:

```
astro dev --background
```

Manage it with `astro dev stop`, `astro dev status`, and `astro dev logs`.

## Checks

Run from `site/` before committing:

```powershell
npm test
npm run check
$env:PAGES_BASE="/HiyoDyna"; npm run build
node tests/check-build.mjs
```

`PAGES_BASE` must match the GitHub Pages path; omit it only for a local root build.

## Fonts

The bundled fonts are subsets of `../assets/fonts`. Regenerate them with `pyftsubset` when adding characters outside Latin, punctuation, `·`, dashes, and `→`.
