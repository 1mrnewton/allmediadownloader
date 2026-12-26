// Writes theme.css and content/theme.js from the app's own tokens, so that
// the extension and the app cannot drift apart. Run it with `bun run theme`
// after a change to apps/allmedia-desktop/src/theme.rs; a test compares.

import { join } from "node:path";

const root = join(import.meta.dir, "..");
const SOURCE = join(root, "../../apps/allmedia-desktop/src/theme.rs");
const HEAD = "Made by tools/theme.js from the app's theme.rs. Do not edit.";

/** The tokens the extension uses. */
const COLOURS = [
  "bg_raised", "bg_field", "fill_hover", "fill_pressed",
  "border_hairline", "border_control", "border_strong", "border_raised",
  "text_primary", "text_secondary", "text_tertiary", "text_disabled", "text_on_accent",
  "accent", "accent_text", "focus_ring", "state_failed", "state_warning", "danger_subtle", "shadow_menu",
];
const SIZES = [
  "SP_2", "SP_4", "SP_6", "SP_8", "SP_12", "R_SM", "R_MD", "BORDER", "FOCUS_GAP",
  "CONTROL_SM", "CONTROL_MD", "CHECKBOX", "ICON", "MARK", "TAG_H",
];
const TEXTS = ["TEXT_XS", "TEXT_SM", "TEXT_SM_STRONG", "TEXT_MD", "TEXT_MD_STRONG"];
const WEIGHTS = { NORMAL: 400, MEDIUM: 500, SEMIBOLD: 600 };

const css = (name) => `--${name.toLowerCase().replaceAll("_", "-")}`;

function find(text, pattern, what) {
  const found = pattern.exec(text);
  if (!found) throw new Error(`theme.rs has no ${what}`);
  return found;
}

function colours(source, theme) {
  const body = find(source, new RegExp(`fn ${theme}\\(\\) -> Self \\{([^]*?)\\n    \\}`), `theme "${theme}"`)[1];
  const all = Object.fromEntries(
    COLOURS.map((name) => [name, `#${find(body, new RegExp(`\\b${name}: ca?\\(0x([0-9A-F]+)\\)`), name)[1]}`]),
  );
  // The surfaces of design system section 2.1, for a box that must stay opaque.
  all.bg_raised_hover = over(all.fill_hover, all.bg_raised);
  all.bg_raised_pressed = over(all.fill_pressed, all.bg_raised);
  return Object.entries(all).map(([name, value]) => `${css(name)}: ${value};`);
}

function over(ink, ground) {
  const bytes = (hex) => hex.slice(1).match(/../g).map((one) => parseInt(one, 16));
  const [r, g, b, alpha] = bytes(ink);
  const mixed = bytes(ground).map((below, i) => Math.round(below + ([r, g, b][i] - below) * (alpha / 255)));
  return `#${mixed.map((one) => one.toString(16).padStart(2, "0")).join("").toUpperCase()}`;
}

function sizes(source) {
  const lengths = SIZES.map((name) => {
    const [, value] = find(source, new RegExp(`const ${name}: f32 = ([\\d.]+);`), name);
    return `${css(name)}: ${Number(value)}px;`;
  });
  const texts = TEXTS.map((name) => {
    const [, size, line, weight] = find(
      source,
      new RegExp(`const ${name}: TextToken = t\\(([\\d.]+), ([\\d.]+), FontWeight::(\\w+)\\);`),
      name,
    );
    return `${css(name)}: ${WEIGHTS[weight]} ${Number(size)}px/${Number(line)}px system-ui, sans-serif;`;
  });
  // The app has a colour and a width of the same name.
  const ring = find(source, /const FOCUS_RING: f32 = ([\d.]+);/, "FOCUS_RING")[1];
  return [...lengths, `--focus-ring-width: ${Number(ring)}px;`, ...texts];
}

const block = (selector, lines, indent = "") =>
  `${indent}${selector} {\n${lines.map((line) => `${indent}  ${line}\n`).join("")}${indent}}\n`;

export async function make() {
  const source = await Bun.file(SOURCE).text();
  const [light, dark, fixed] = [colours(source, "light"), colours(source, "dark"), sizes(source)];
  return {
    "theme.css":
      `/* ${HEAD} */\n\n` +
      block(":root", ["color-scheme: light dark;", ...fixed, ...light]) +
      `\n@media (prefers-color-scheme: dark) {\n${block(":root", dark, "  ")}}\n`,
    "content/theme.js":
      `// ${HEAD}\n// The button on a page is always dark: it has to be readable on any video.\n` +
      `globalThis.AllMedia ??= {};\nglobalThis.AllMedia.theme = \`\n${block(":host", [...fixed, ...dark])}\`;\n`,
  };
}

if (import.meta.main) {
  for (const [name, text] of Object.entries(await make())) await Bun.write(join(root, name), text);
}
