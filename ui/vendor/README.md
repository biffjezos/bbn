# Third-party browser assets (self-hosted)

Served from our own origin so no CDN can change the code that handles passwords and keys.
The files are copied unmodified from the npm packages below; `SHA256SUMS` lists their hashes and
`scripts/vendor-assets.sh` re-creates them and fails if a hash differs.

| Package | Version | Files |
|---|---|---|
| bootstrap | 5.3.2 | `bootstrap/bootstrap.min.css`, `bootstrap/bootstrap.bundle.min.js` (MIT) |
| bootstrap-icons | 1.11.3 | `bootstrap-icons/bootstrap-icons.min.css`, `bootstrap-icons/fonts/*` (MIT) |
| @fontsource/playfair-display, @fontsource/dm-sans | 5.3.0 | `fonts/fonts.css`, `fonts/files/*` (OFL-1.1; Playfair 700/900/700 italic, DM Sans 300-600; latin, latin-ext, vietnamese) |
| leaflet | 1.9.4 | `leaflet/leaflet.css`, `leaflet/leaflet.js`, `leaflet/images/*` (BSD-2-Clause) |

To update: change the versions in `scripts/vendor-assets.sh`, run it, review the diff, commit.
