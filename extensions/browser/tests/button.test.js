import { expect, test } from "bun:test";
import { Page, load, settle } from "./dom.js";

const AllMedia = await load();
const FILM = "https://cdn.test/film.mp4";

/** A page with the script running; `answers` are those of the background script. */
async function open(answers = {}) {
  const page = new Page();
  const all = { hello: { on: true }, player: { state: "ready", id: 3 }, download: { state: "sent" }, ...answers };
  page.asked = [];
  let hear;
  const runtime = {
    id: "x",
    onMessage: { addListener: (listener) => (hear = listener) },
    sendMessage: async (message) => {
      page.asked.push(message);
      const answer = all[message.type];
      return typeof answer === "function" ? answer(message) : (answer ?? {});
    },
  };
  page.runtime = runtime;
  page.tell = (message, id = "x") => hear(message, { id });
  page.of = (type) => page.asked.filter((message) => message.type === type);
  AllMedia.watch(page, runtime, page.dom);
  await settle();
  Object.defineProperty(page, "box", {
    get: () => page.document.querySelector("allmedia-button")?.shadow.querySelector(".box") ?? null,
  });
  page.label = () => (page.box && !page.box.hidden ? page.box.querySelector("span").textContent : null);
  return page;
}

test("the button comes with the pointer and goes two seconds after it stops", async () => {
  const page = await open();
  page.player("video", FILM, { left: 100, top: 50 });
  await page.point(50, 60);
  expect(page.label()).toBeNull();
  await page.point(200, 100);
  expect(page.label()).toBe("Download this video");
  expect(page.box.style).toMatchObject({ top: "58px", right: "268px" });
  await page.later(1500);
  await page.point(210, 100);
  await page.later(1900);
  expect(page.label()).toBe("Download this video");
  await page.later(200);
  expect(page.label()).toBeNull();
  await page.point(220, 100);
  expect(page.label()).toBe("Download this video");
  await page.point(900, 900);
  expect(page.label()).toBeNull();
});

test("no button on players below 200 by 120, or where nothing was caught", async () => {
  const page = await open();
  page.player("video", FILM, { width: 199, height: 300 });
  page.player("video", FILM, { left: 300, width: 400, height: 119 });
  await page.point(100, 100);
  await page.point(400, 100);
  expect(page.of("player")).toEqual([]);

  const none = await open({ player: { state: "none" } });
  none.player("video", FILM);
  await none.point(100, 100);
  expect(none.label()).toBeNull();
});

test("a click hands the video over and says so for two seconds", async () => {
  let answer;
  const page = await open({ download: () => new Promise((resolve) => (answer = resolve)) });
  page.player("video", FILM);
  await page.point(100, 100);
  const main = page.box.querySelector(".main");
  // The page can't press it.
  main.fire("click", { isTrusted: false });
  expect(page.of("download")).toEqual([]);
  main.fire("click");
  main.fire("click");
  await settle();
  expect(page.of("download")).toEqual([{ type: "download", id: 3 }]);
  expect(page.label()).toBe("Sending to All Media Downloader…");
  await page.later(10_000);
  expect(page.label()).toBe("Sending to All Media Downloader…");
  answer({ state: "sent" });
  await settle();
  expect(page.label()).toBe("Sent to All Media Downloader");
  expect(page.box.querySelector(".main").localName).toBe("div");
  await page.later(1900);
  expect(page.label()).toBe("Sent to All Media Downloader");
  await page.later(200);
  expect(page.label()).toBeNull();
});

test("the sentence for an app that does not run stays for four seconds", async () => {
  const page = await open({ download: { state: "not_running", message: "" } });
  page.player("video", FILM);
  await page.point(100, 100);
  page.box.querySelector(".main").fire("click");
  await page.later(3900);
  expect(page.label()).toBe("All Media Downloader isn’t running. Open it and try again.");
  await page.later(200);
  expect(page.label()).toBeNull();
});

test("a video that was not added: the label says why, for four seconds", async () => {
  const page = await open({ download: { state: "not_added", message: "Magnet links can’t be downloaded yet." } });
  page.player("video", FILM);
  await page.point(100, 100);
  page.box.querySelector(".main").fire("click");
  await page.later(3900);
  expect(page.label()).toBe("Not added: Magnet links can’t be downloaded yet.");
  expect(page.box.querySelector(".main").dataset.kind).toBe("failed");
  await page.later(200);
  expect(page.label()).toBeNull();
});

test("the reason is cut to a short one, and is not made up", () => {
  const said = (message) => AllMedia.outcome({ state: "not_added", message }).text;
  expect(said("a ".repeat(50))).toBe(`Not added: ${"a ".repeat(50)}`);
  expect(said("Because of ".repeat(20))).toBe(`Not added: ${"Because of ".repeat(9).trim()}…`);
  expect(said("😀".repeat(101))).toBe(`Not added: ${"😀".repeat(100)}…`);
  expect(said("")).toBe("All Media Downloader didn’t take this.");
});

test("a protected video is told at once and has no button to press", async () => {
  const page = await open();
  const player = page.player("video", "blob:https://site.test/1");
  await page.point(100, 100);
  page.document.fire("encrypted", { target: player });
  page.document.fire("encrypted", { target: player });
  await settle();
  expect(page.of("protected")).toEqual([{ type: "protected", stream: true }]);
  expect(page.label()).toBe("DRM-protected, can’t be downloaded");
  const main = page.box.querySelector(".main");
  expect([main.localName, main.dataset.kind]).toEqual(["div", "protected"]);
  main.fire("click");
  await settle();
  expect(page.of("download")).toEqual([]);

  const known = await open({ player: { state: "protected" } });
  known.player("video", FILM);
  await known.point(100, 100);
  expect(known.label()).toBe("DRM-protected, can’t be downloaded");
});

test("a report of a key that did not arrive is made again, and the page is not called free before", async () => {
  let works = false;
  const page = await open({
    protected: () => {
      if (!works) throw new Error("Could not establish connection.");
      return {};
    },
  });
  page.document.fire("encrypted", { target: page.player("video", "blob:https://site.test/1") });
  await page.later(100);
  page.tell({ type: "again", on: true, round: 4 });
  await page.later(1000);
  expect(page.of("protected").length).toBeGreaterThan(0);
  expect(page.of("looked")).toEqual([]);
  works = true;
  await page.later(6000);
  expect(page.of("looked")).toEqual([{ type: "looked", round: 4 }]);
  const reports = page.of("protected").length;
  await page.later(60_000);
  expect(page.of("protected")).toHaveLength(reports);
});

test("a player that has keys counts as protected without the event", async () => {
  const page = await open();
  page.player("video", "blob:https://site.test/1").mediaKeys = {};
  await page.later(600);
  expect(page.of("protected")).toHaveLength(1);
});

test("the cross hides the button on this page, until the address changes", async () => {
  const page = await open();
  page.player("video", FILM);
  await page.point(100, 100);
  page.box.querySelector(".close").fire("click");
  await page.point(110, 100);
  expect(page.label()).toBeNull();
  page.location.href = "https://site.test/next";
  page.changed();
  await page.later(600);
  await page.point(120, 100);
  expect(page.label()).toBe("Download this video");
});

test("players are reported once, and looked at no more than twice a second", async () => {
  const page = await open();
  let looks = 0;
  const { querySelectorAll } = page.document;
  page.document.querySelectorAll = function (selectors) {
    if (selectors === "*") looks += 1;
    return querySelectorAll.call(this, selectors);
  };
  const film = page.player("video", FILM);
  Object.assign(film, { videoWidth: 1080, videoHeight: 1920 });
  page.player("audio", "https://cdn.test/song.mp3");
  page.player("video", "blob:https://site.test/1");
  page.player("video", "blob:https://site.test/2", { width: 100, height: 60 });
  page.player("video", ""); // a camera: no address
  for (let i = 0; i < 100; i++) {
    page.changed();
    await page.later(10);
  }
  expect(looks).toBeLessThanOrEqual(2);
  expect(page.of("media")).toEqual([
    {
      type: "media",
      items: [
        { src: FILM, media: "video", height: 1080 },
        { src: "https://cdn.test/song.mp3", media: "audio" },
        { stream: true, media: "video" },
      ],
    },
  ]);
  expect(page.observers).toHaveLength(1);
  await page.later(5000);
  expect(looks).toBeLessThanOrEqual(2);
});

test("players are reported again when the list was cleared", async () => {
  const page = await open();
  page.player("video", FILM);
  await page.later(600);
  page.show({ persisted: false });
  await page.later(600);
  expect(page.of("media")).toHaveLength(1);
  page.show({ persisted: true });
  await page.later(600);
  page.tell({ type: "again", on: true });
  await page.later(600);
  expect(page.of("media")).toHaveLength(3);
});

test("switched off it only listens for encrypted media", async () => {
  const page = await open({ hello: { on: false } });
  const player = page.player("video", FILM);
  await page.point(100, 100);
  await page.later(1000);
  expect(page.asked).toEqual([{ type: "hello" }]);
  expect(page.observers[0].on).toBe(false);
  expect(page.document.heard("pointermove")).toBe(0);
  page.document.fire("encrypted", { target: player });
  expect(page.of("protected")).toEqual([{ type: "protected", src: FILM }]);

  page.tell({ type: "catch", on: true }, "another extension");
  expect(page.observers[0].on).toBe(false);
  page.tell({ type: "catch", on: true });
  await page.later(600);
  expect(page.of("media")).toHaveLength(1);
  page.tell({ type: "catch", on: false });
  expect(page.observers[0].on).toBe(false);
});

test("the outcome of the menu is told in the corner of the window", async () => {
  const page = await open();
  page.tell({ type: "notice", state: "not_added", message: "The disk is full." });
  expect(page.label()).toBe("Not added: The disk is full.");
  expect(page.box.style).toMatchObject({ top: "8px", right: "8px" });
});

test("a script left over from an earlier version takes itself away", async () => {
  const page = await open();
  page.player("video", FILM);
  await page.point(100, 100);
  page.runtime.id = undefined;
  page.runtime.sendMessage = () => {
    throw new Error("Extension context invalidated.");
  };
  await page.later(1500);
  await page.point(110, 100);
  expect(page.document.querySelector("allmedia-button")).toBeNull();
  expect(page.document.heard("pointermove") + page.document.heard("encrypted")).toBe(0);
});

test("the page can't look into the box", async () => {
  const page = await open();
  page.player("video", FILM);
  await page.point(100, 100);
  expect(page.document.querySelector("allmedia-button").shadowMode).toBe("closed");
});
