import { hueFor, initials } from "../util";

/** Initials avatar with a stable per-user hue (C3 detail polish). */
export function Avatar({ id, name, size = "md" }: { id: string; name: string; size?: "sm" | "md" }) {
  const hue = hueFor(id);
  return (
    <div
      className={
        size === "md"
          ? "flex h-9 w-9 shrink-0 items-center justify-center rounded-full text-xs font-semibold"
          : "flex h-6 w-6 shrink-0 items-center justify-center rounded-full text-[10px] font-semibold"
      }
      style={{ backgroundColor: `hsl(${hue} 45% 24%)`, color: `hsl(${hue} 70% 72%)` }}
      aria-hidden="true"
    >
      {initials(name)}
    </div>
  );
}
