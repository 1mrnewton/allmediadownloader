// The app's icons (apps/allmedia-desktop/assets/icons), drawn into a document
// element by element. A test compares the shapes with the app's files.

globalThis.AllMedia ??= {};

globalThis.AllMedia.shapes = {
  download: { size: 16, paths: ["M7.75 1v9M3.25 5.75l4.5 4.5 4.5-4.5", "M1.5 13.75H14"] },
  warning: { size: 16, paths: ["M7.75 2.75l5.5 10.5h-11z", "M7.75 6.5v3M7.75 10.5V12"] },
  close: { size: 16, paths: ["m3 3 10 10M13 3 3 13"] },
  "mark-warning": { size: 12, solid: true, paths: ["M6 .5l6 11H0zM5 4.5V8h2V4.5zM5 9v1.5h2V9z"] },
  "mark-done": { size: 12, stroke: 2, paths: ["m1.25 6.25 3.25 3.25 6.25-6.5"] },
};

globalThis.AllMedia.icon = (document, name) => {
  const { size, solid, stroke = 1.5, paths } = globalThis.AllMedia.shapes[name];
  const make = (tag, attributes) => {
    const element = document.createElementNS("http://www.w3.org/2000/svg", tag);
    for (const [key, value] of Object.entries(attributes)) element.setAttribute(key, value);
    return element;
  };
  const svg = make("svg", {
    viewBox: `0 0 ${size} ${size}`,
    width: size,
    height: size,
    "aria-hidden": "true",
    ...(solid ? { fill: "currentColor", "fill-rule": "evenodd" } : { fill: "none", stroke: "currentColor", "stroke-width": stroke }),
  });
  svg.append(...paths.map((d) => make("path", { d })));
  return svg;
};
