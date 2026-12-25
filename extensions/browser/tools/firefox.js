// Puts the add-on for Firefox together in target/browser-firefox of the
// repository: the same files, with manifest.firefox.json laid over
// manifest.json. A key replaces the one below it, and `null` removes it.

import { cp, mkdir, rm } from "node:fs/promises";
import { join } from "node:path";

const root = join(import.meta.dir, "..");
const PARTS = ["background.js", "content.js", "content", "icons", "lib", "popup.css", "popup.html", "popup.js", "theme.css"];

export async function manifest() {
  const [base, over] = await Promise.all(
    ["manifest.json", "manifest.firefox.json"].map((name) => Bun.file(join(root, name)).json()),
  );
  return Object.fromEntries(Object.entries({ ...base, ...over }).filter(([, value]) => value !== null));
}

/** Writes the add-on to `folder`, which is emptied first. */
export async function build(folder) {
  await rm(folder, { recursive: true, force: true });
  await mkdir(folder, { recursive: true });
  for (const part of PARTS) await cp(join(root, part), join(folder, part), { recursive: true });
  await Bun.write(join(folder, "manifest.json"), `${JSON.stringify(await manifest(), null, 2)}\n`);
}

if (import.meta.main) {
  const folder = join(root, "../../target/browser-firefox");
  await build(folder);
  console.log(join(folder, "manifest.json"));
}
