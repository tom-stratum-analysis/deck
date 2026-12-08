/** Small shared helpers (pure). */

/** Stable hue (0-359) derived from a user id — per-user avatar color. */
export function hueFor(id: string): number {
  let h = 0;
  for (let i = 0; i < id.length; i += 1) {
    h = (h * 31 + id.charCodeAt(i)) >>> 0;
  }
  return h % 360;
}

/** Up to two initials from a display name ("Ada Lovelace" -> "AL"). */
export function initials(displayName: string): string {
  const parts = displayName.trim().split(/\s+/).slice(0, 2);
  const letters = parts.map((p) => p.charAt(0).toUpperCase());
  return letters.join("") || "?";
}

const timeFmt = new Intl.DateTimeFormat(undefined, {
  hour: "numeric",
  minute: "2-digit",
});

export function formatTime(iso: string): string {
  const d = new Date(iso);
  return Number.isNaN(d.getTime()) ? "" : timeFmt.format(d);
}
