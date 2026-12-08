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

/** C6: relative time for the notification panel ("3m", "2h", "4d"). */
export function timeAgo(iso: string): string {
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return "";
  const s = Math.max(0, (Date.now() - d.getTime()) / 1000);
  if (s < 60) return "now";
  if (s < 3600) return `${Math.floor(s / 60)}m`;
  if (s < 86400) return `${Math.floor(s / 3600)}h`;
  return `${Math.floor(s / 86400)}d`;
}

/** C5: human-readable byte sizes ("12.5 KB", "1.2 MB", "900 B"). */
export function formatBytes(n: number): string {
  if (!Number.isFinite(n) || n < 0) return "";
  if (n < 1024) return `${n} B`;
  const units = ["KB", "MB", "GB"];
  let v = n;
  let u = -1;
  do {
    v /= 1024;
    u += 1;
  } while (v >= 1024 && u < units.length - 1);
  return `${v >= 10 ? Math.round(v) : v.toFixed(1)} ${units[u]}`;
}

const utcDayFmt = new Intl.DateTimeFormat("en-GB", {
  timeZone: "UTC",
  day: "2-digit",
  month: "short",
});

/**
 * C12b: "YYYY-MM-DD" (a UTC calendar date from the analytics series) ->
 * "08 Dec" — the daily-activity x-axis. Fixed locale + UTC zone so the label
 * never drifts with the host's locale or timezone.
 */
export function utcDateLabel(date: string): string {
  const d = new Date(`${date}T00:00:00Z`);
  return Number.isNaN(d.getTime()) ? "" : utcDayFmt.format(d);
}
