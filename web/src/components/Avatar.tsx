import { hueFor, initials } from "../util";

/**
 * Initials avatar with a stable per-user hue (C3 detail polish).
 * C9: bots get a distinct neutral slate (no per-user hue) so they read as
 * systems, not people, at a glance.
 */
export function Avatar({
  id,
  name,
  size = "md",
  isBot = false,
}: {
  id: string;
  name: string;
  size?: "sm" | "md";
  /** C9: bot identity — neutral slate instead of the per-user hue. */
  isBot?: boolean;
}) {
  const hue = hueFor(id);
  const bg = isBot ? "hsl(215 9% 22%)" : `hsl(${hue} 45% 24%)`;
  const fg = isBot ? "hsl(215 12% 70%)" : `hsl(${hue} 70% 72%)`;
  return (
    <div
      className={
        size === "md"
          ? "flex h-9 w-9 shrink-0 items-center justify-center rounded-full text-xs font-semibold"
          : "flex h-6 w-6 shrink-0 items-center justify-center rounded-full text-[10px] font-semibold"
      }
      style={{ backgroundColor: bg, color: fg }}
      aria-hidden="true"
    >
      {initials(name)}
    </div>
  );
}
