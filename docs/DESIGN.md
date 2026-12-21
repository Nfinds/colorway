# Colorway Design System

Colorway is a calm, neutral Windows 11 instrument for monitor profiles, HDR/ACM, GPU color, ICC profiles, and DDC/CI settings.

## Two Visual Rules (UI Chrome vs. Brand Icon)

1. **App UI Chrome — The Neutral Ring Rule:**
   Color belongs to the monitors, not to the tool. Surfaces stay strictly neutral (Ink `#0B0B0C` / dark greys `#131315`, `#1A1A1D`, `#242428`; or pure White `#FFFFFF` / light greys `#F6F6F7`, `#EFEFF1`, `#E5E5E8`). Emerald (`#10936B` dark, `#0A7A58` light for WCAG 3:1+ contrast) is used **only as a ring** (active profile marker, focus ring, in-sync ring) — never as a surface fill, bar, or neon glow.
2. **App Icon & Hero Mark — 2026-12-14 Brand Rule (no outer ring):**
   `assets/icon.svg` (plus pixel-snapped `assets/icon-16.svg` and `assets/icon-24.svg`) sits on a rounded `#0B0B0C` squircle tile (`rx="108"` on `512×512`) with transparent outer corners, sculptural `#FFFFFF` + `#24262A` display geometry, and the emerald `#10936B` tone-curve ribbon **inside the motif** (~24.8% of white+emerald area). No outer ring, no gradients, no glow.

## Typography & Accessibility

- Runtime Windows fonts only (zero bundled font licenses): `Segoe UI` (`seguisb.ttf` for semibold), `Cascadia Mono` (fallback `consola.ttf`), `Segoe Fluent Icons` (fallback `segmdl2.ttf`).
- Tabular numerals (`tabular-nums` / monospace) for live readouts, brightness, matrix entries, and hotkeys.
- Interactive control borders (`edge_strong`: Dark `#66666C`, Light `#86868E`) and emerald accent rings meet WCAG 2.1 SC 1.4.11 non-text contrast (>= 3:1).
- Status is never conveyed by color alone: every state pairs a shape/ring/icon with plain English words.
- Keyboard-first: `Ctrl+K` palette, `Ctrl+1..4` views, `F5` refresh, `B` hold sRGB compare in Color Lab, `Backspace`/`Delete` or double-click on a slider number to reset, `Ctrl+W` close.

## Hero & README Assets

- `docs/hero/hero.html` renders `assets/readme/hero-dark.png` and `assets/readme/hero-light.png` (`1600×860`, flat `#0B0B0C` / `#FFFFFF`, no radial glow), embedded via `<picture>` in `README.md`.
- Regenerate icons with `tools/build-icons.ps1` (verifies all 4 corners have `alpha == 0` across all 7 ICO sizes: `16, 24, 32, 48, 64, 128, 256`).
