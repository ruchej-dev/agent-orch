# Orch visual assets

- `orch-icon.svg` / `orch-icon.png` — square app icon (512×512).
- `orch-logo.svg` / `orch-logo.png` — horizontal logo with the wordmark (1200×360).
- `orch-social.svg` / `orch-social.png` — GitHub repository social preview (1280×640).

The SVG sources use the Orch TUI palette and need no external fonts to render as shapes or
system UI/monospace text. To set the GitHub social preview, upload `orch-social.png` under
**Settings → General → Social preview**. The PNG files are rendered from the SVG sources with
`rsvg-convert`.
