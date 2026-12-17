import { token } from "nsh";

export function songUrl(uri: string) {
  const id = /^netease:track:([1-9]\d*)$/.exec(uri)?.[1];
  return id ? `https://music.163.com/song?id=${id}` : undefined;
}

function xml(text: string) {
  return text.replace(/[\x00-\x1f]/g, " ").replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
}

// Bound each row in half-em units. Keep surrogate pairs intact when wrapping.
function rows(text: string, width: number, limit: number) {
  const result = [""];
  let used = 0;
  for (const char of text.trim()) {
    const units = char.charCodeAt(0) < 128 ? 1 : 2;
    if (used + units > width) {
      if (result.length === limit) {
        result[limit - 1] += "…";
        break;
      }
      result.push("");
      used = 0;
    }
    result[result.length - 1] += char;
    used += units;
  }
  return result.map(xml);
}

export function lyricPoster(words: string, title: string, artist: string) {
  const verse = rows(words, 24, 6);
  return `<svg xmlns="http://www.w3.org/2000/svg" width="1080" height="1350" viewBox="0 0 1080 1350">
<rect width="1080" height="1350" fill="${token("background")}"/>
<g font-family="system-ui, sans-serif" fill="${token("foreground")}">
<text x="96" y="136" font-size="36" letter-spacing="5">nsh-music</text>
<path d="M96 225h96" stroke="${token("primary")}" stroke-width="10"/>
${verse.map((line, i) => `<text x="96" y="${650 + (i - (verse.length - 1) / 2) * 106}" font-weight="700" font-size="64">${line}</text>`).join("\n")}
<path d="M96 1060h888" stroke="${token("muted-foreground")}"/>
<text x="96" y="1150" font-weight="600" font-size="44">${rows(title, 34, 1)[0]}</text>
<text x="96" y="1220" fill="${token("muted-foreground")}" font-size="36">${rows(artist, 42, 1)[0]}</text>
</g></svg>`;
}
