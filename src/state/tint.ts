// The player's controls' colour (the play button, the position and volume,
// toggles that are on): the theme's foreground, white on the dark player,
// so they read over the music light.

import { token } from "nsh";

function toHex(r: number, g: number, b: number): string {
  const c = (v: number) => Math.round(Math.max(0, Math.min(255, v))).toString(16).padStart(2, "0");
  return `#${c(r)}${c(g)}${c(b)}`;
}

/** The controls' colour now (tracked). */
export function tint(): string {
  return String(token("foreground"));
}

/** A colour with an alpha (0..1), multiplied into any it has: a
 * translucent fill that lets what is behind show through. Takes `#rgb`,
 * `#rrggbb`, `#rrggbbaa` and `rgb()`/`rgba()` (what `token()` may give);
 * anything else comes back as it is. */
export function alpha(color: string, a: number): string {
  const rgba = parseColor(color);
  if (!rgba) return color;
  const [r, g, b, own] = rgba;
  const k = Math.round(Math.max(0, Math.min(1, a * own)) * 255);
  return toHex(r, g, b) + k.toString(16).padStart(2, "0");
}

function parseColor(color: string): [number, number, number, number] | null {
  const c = color.trim();
  let m = /^#([0-9a-f]{3})$/i.exec(c);
  if (m) {
    const [r, g, b] = [...m[1]].map((d) => parseInt(d + d, 16));
    return [r, g, b, 1];
  }
  m = /^#([0-9a-f]{6})([0-9a-f]{2})?$/i.exec(c);
  if (m) {
    const n = parseInt(m[1], 16);
    return [(n >> 16) & 255, (n >> 8) & 255, n & 255, m[2] ? parseInt(m[2], 16) / 255 : 1];
  }
  m = /^rgba?\(\s*([\d.]+)[\s,]+([\d.]+)[\s,]+([\d.]+)(?:[\s,/]+([\d.]+%?))?\s*\)$/i.exec(c);
  if (m) {
    const own = m[4] === undefined ? 1 : m[4].endsWith("%") ? parseFloat(m[4]) / 100 : parseFloat(m[4]);
    return [+m[1], +m[2], +m[3], own];
  }
  return null;
}
