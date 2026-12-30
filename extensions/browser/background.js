import { start } from "./lib/extension.js";

start(globalThis.browser ?? globalThis.chrome, globalThis.navigator);
