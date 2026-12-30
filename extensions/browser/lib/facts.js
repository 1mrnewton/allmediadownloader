// Facts of a file in the app's own words and figures.

const UNITS = ["B", "KB", "MB", "GB", "TB"];

/** Units of 1024 and three significant digits, as everywhere in the app. */
export function size(bytes) {
  let value = bytes;
  let unit = 0;
  // Rounded, so that "1024 KB" is never written.
  while (Math.round(value) >= 1024 && unit < UNITS.length - 1) {
    value /= 1024;
    unit += 1;
  }
  if (!unit) return `${value} B`;
  return `${value.toFixed(value < 9.995 ? 2 : value < 99.95 ? 1 : 0)} ${UNITS[unit]}`;
}

export function facts({ stream, height, format, size: bytes }) {
  if (stream) return "Stream";
  return [height ? `${height}p` : null, format, bytes ? size(bytes) : null].filter(Boolean).join(" · ");
}
