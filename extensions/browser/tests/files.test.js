import { expect, test } from "bun:test";
import { Glob } from "bun";
import { mkdir, mkdtemp, rm } from "node:fs/promises";
import { join } from "node:path";
import { build, manifest as firefox } from "../tools/firefox.js";
import { make } from "../tools/theme.js";
import { load } from "./dom.js";

const root = join(import.meta.dir, "..");
const read = (name) => Bun.file(join(root, name)).text();
const chrome = JSON.parse(await read("manifest.json"));
const MANIFESTS = { "Chrome and Edge": chrome, Firefox: await firefox() };

/** Every value in a manifest that names a file. */
function files(value) {
  if (typeof value === "string") return /^[\w/-]+\.(js|html|css|png|svg)$/.test(value) ? [value] : [];
  return value && typeof value === "object" ? Object.values(value).flatMap(files) : [];
}

for (const [name, manifest] of Object.entries(MANIFESTS)) {
  test(`${name}: every file of the manifest exists`, async () => {
    const all = files(manifest);
    expect(all).toContain("popup.html");
    expect(all).toContain("background.js");
    for (const file of all) expect([file, await Bun.file(join(root, file)).exists()]).toEqual([file, true]);
  });

  test(`${name}: every permission is explained in the README`, async () => {
    const readme = await read("README.md");
    for (const permission of [...manifest.permissions, ...manifest.optional_permissions, ...manifest.host_permissions]) {
      expect(readme).toMatch(new RegExp(`^\\|.*\`${RegExp.escape(permission)}\`.*\\| \\S`, "m"));
    }
    // Asked for at the click that needs it, and never had before.
    expect(manifest.optional_permissions).toEqual(["cookies"]);
    expect(manifest.permissions).not.toContain("cookies");
    expect(manifest.optional_host_permissions).toBeUndefined();
    expect(manifest.web_accessible_resources).toBeUndefined();
  });
}

test("every permission is used", async () => {
  const code = await Promise.all([...new Glob("lib/*.js").scanSync(root)].map(read)).then((all) => all.join("\n"));
  const used = { nativeMessaging: "runtime.connectNative", contextMenus: "api.contextMenus.", storage: "storage.session" };
  for (const permission of chrome.permissions) expect(code).toContain(used[permission] ?? `api.${permission}.`);
});

test("Firefox gets what differs and nothing else", async () => {
  const manifest = await firefox();
  expect(manifest.background).toEqual({ scripts: ["background.js"], type: "module" });
  expect(manifest.browser_specific_settings.gecko.id).toBe("allmedia@1mrnewton.github.io");
  expect(manifest).not.toHaveProperty("minimum_chrome_version");
  expect(manifest.permissions).toEqual(chrome.permissions);
  expect(manifest.content_scripts).toEqual(chrome.content_scripts);

  const target = join(root, "../../target");
  await mkdir(target, { recursive: true });
  const folder = await mkdtemp(join(target, "browser-test-"));
  try {
    await build(folder);
    expect(await Bun.file(join(folder, "manifest.json")).json()).toEqual(manifest);
    for (const file of files(manifest)) expect(await Bun.file(join(folder, file)).exists()).toBe(true);
    expect(await Bun.file(join(folder, "package.json")).exists()).toBe(false);
  } finally {
    await rm(folder, { recursive: true });
  }
});

test("no packages, no code from elsewhere, no text that becomes HTML or code", async () => {
  const pack = JSON.parse(await read("package.json"));
  expect(Object.keys(pack).filter((key) => /dependencies/i.test(key))).toEqual([]);
  for (const file of new Glob("**/*.{js,html,css}").scanSync(root)) {
    if (file.startsWith("tests/")) continue;
    const text = await read(file);
    expect([file, /innerHTML|outerHTML|insertAdjacentHTML|eval\(|new Function|document\.write/.test(text)]).toEqual([file, false]);
    // Addresses in imports and tags are paths of this folder.
    for (const [, path] of text.matchAll(/(?:from |import\(?|src=|href=)"([^"]+)"/g)) {
      expect([file, path.startsWith("node:") || !/^(\w+:|\/\/)/.test(path)]).toEqual([file, true]);
    }
  }
});

test("colours and sizes are the app's", async () => {
  for (const [name, text] of Object.entries(await make())) expect([name, await read(name)]).toEqual([name, text]);
  const badge = /const BADGE = "(#\w+)"/.exec(await read("lib/extension.js"))[1];
  expect(await read("theme.css")).toContain(`:root {\n  color-scheme: light dark;`);
  expect(/--accent: (#\w+);/.exec(await read("theme.css"))[1]).toBe(badge);
});

test("styles use tokens only", async () => {
  const { STYLE, theme } = await load();
  for (const text of [await read("popup.css"), STYLE]) {
    expect(text).not.toMatch(/#[0-9a-f]{3,8}\b(?=[^{}]*;)/i);
    for (const [, name] of text.matchAll(/var\((--[\w-]+)\)/g)) expect(theme).toContain(`${name}: `);
  }
});

test("icons are the app's", async () => {
  const { shapes } = await load();
  for (const [name, { size, solid, stroke = 1.5, paths }] of Object.entries(shapes)) {
    const svg = await read(`../../apps/allmedia-desktop/assets/icons/${name}.svg`);
    expect([...svg.matchAll(/ d="([^"]+)"/g)].map(([, d]) => d)).toEqual(paths);
    expect(svg).toContain(`viewBox="0 0 ${size} ${size}"`);
    if (!solid) expect(svg).toContain(`stroke-width="${stroke}"`);
  }
});

test("the icons have the size they are named for", async () => {
  for (const file of new Glob("icons/*.png").scanSync(root)) {
    const bytes = new DataView(await Bun.file(join(root, file)).arrayBuffer());
    const size = Number(/(\d+)\.png$/.exec(file)[1]);
    expect([file, bytes.getUint32(16), bytes.getUint32(20)]).toEqual([file, size, size]);
  }
});
