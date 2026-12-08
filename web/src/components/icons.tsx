interface IconProps {
  className?: string;
}

/** Deck mark: three layered planks. */
export function LogoMark({ className }: IconProps) {
  return (
    <svg viewBox="0 0 32 32" className={className} aria-hidden="true">
      <rect x="4" y="5" width="24" height="7" rx="3.5" fill="currentColor" opacity="0.95" />
      <rect x="7" y="14" width="18" height="7" rx="3.5" fill="currentColor" opacity="0.6" />
      <rect x="10" y="23" width="12" height="5.5" rx="2.75" fill="currentColor" opacity="0.35" />
    </svg>
  );
}

export function SendIcon({ className }: IconProps) {
  return (
    <svg
      viewBox="0 0 20 20"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.7"
      className={className}
      aria-hidden="true"
    >
      <path d="M3 10 17 3l-4 14-3.5-5.5L3 10Z" strokeLinejoin="round" />
      <path d="M9.5 11.5 17 3" strokeLinecap="round" />
    </svg>
  );
}

export function LogoutIcon({ className }: IconProps) {
  return (
    <svg
      viewBox="0 0 20 20"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.7"
      className={className}
      aria-hidden="true"
    >
      <path d="M8 3H4.5A1.5 1.5 0 0 0 3 4.5v11A1.5 1.5 0 0 0 4.5 17H8" strokeLinecap="round" />
      <path d="m13 6 4 4-4 4M17 10H8" strokeLinecap="round" strokeLinejoin="round" />
    </svg>
  );
}

/** C4: thread bubble. */
export function ThreadIcon({ className }: IconProps) {
  return (
    <svg
      viewBox="0 0 20 20"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.7"
      className={className}
      aria-hidden="true"
    >
      <path
        d="M3 4.5A1.5 1.5 0 0 1 4.5 3h11A1.5 1.5 0 0 1 17 4.5v8a1.5 1.5 0 0 1-1.5 1.5H8l-4 3.5V14H4.5A1.5 1.5 0 0 1 3 12.5v-8Z"
        strokeLinejoin="round"
      />
      <path d="M7 7h6M7 10h4" strokeLinecap="round" />
    </svg>
  );
}

/** C4: close (X). */
export function CloseIcon({ className }: IconProps) {
  return (
    <svg
      viewBox="0 0 20 20"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.7"
      className={className}
      aria-hidden="true"
    >
      <path d="m5 5 10 10M15 5 5 15" strokeLinecap="round" />
    </svg>
  );
}

/** C5: paperclip (attach files). */
export function PaperclipIcon({ className }: IconProps) {
  return (
    <svg
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.8"
      className={className}
      aria-hidden="true"
    >
      <path
        d="M21.44 11.05l-9.19 9.19a6 6 0 0 1-8.49-8.49l9.19-9.19a4 4 0 0 1 5.66 5.66l-9.2 9.19a2 2 0 0 1-2.83-2.83l8.49-8.48"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
    </svg>
  );
}

/** C5: document (non-image attachment chip). */
export function DocIcon({ className }: IconProps) {
  return (
    <svg
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.8"
      className={className}
      aria-hidden="true"
    >
      <path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z" strokeLinejoin="round" />
      <path d="M14 2v6h6" strokeLinejoin="round" />
      <path d="M16 13H8M16 17H8" strokeLinecap="round" />
    </svg>
  );
}

/** C6: notification bell. */
export function BellIcon({ className }: IconProps) {
  return (
    <svg
      viewBox="0 0 20 20"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.7"
      className={className}
      aria-hidden="true"
    >
      <path
        d="M10 2.5a5 5 0 0 0-5 5v2.6c0 .8-.3 1.6-.9 2.2l-.8.9v.8h13.4v-.8l-.8-.9a3.1 3.1 0 0 1-.9-2.2V7.5a5 5 0 0 0-5-5Z"
        strokeLinejoin="round"
      />
      <path d="M8.2 16a1.9 1.9 0 0 0 3.6 0" strokeLinecap="round" />
    </svg>
  );
}

/** C6: settings gear. */
export function GearIcon({ className }: IconProps) {
  return (
    <svg
      viewBox="0 0 20 20"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.7"
      className={className}
      aria-hidden="true"
    >
      <circle cx="10" cy="10" r="2.4" />
      <path
        d="M10 2.8 11 4.7a5.6 5.6 0 0 1 1.9.8l2.2-.6 1.3 2.2-1.4 1.7c.1.4.1.8.1 1.2s0 .8-.1 1.2l1.4 1.7-1.3 2.2-2.2-.6a5.6 5.6 0 0 1-1.9.8L10 17.2l-1-1.9a5.6 5.6 0 0 1-1.9-.8l-2.2.6-1.3-2.2 1.4-1.7a6 6 0 0 1 0-2.4L3.6 7.1l1.3-2.2 2.2.6a5.6 5.6 0 0 1 1.9-.8l1-1.9Z"
        strokeLinejoin="round"
      />
    </svg>
  );
}

/** C6: admin shield. */
export function ShieldIcon({ className }: IconProps) {
  return (
    <svg
      viewBox="0 0 20 20"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.7"
      className={className}
      aria-hidden="true"
    >
      <path
        d="M10 2 4 4.5v5c0 3.8 2.6 6.6 6 8 3.4-1.4 6-4.2 6-8v-5L10 2Z"
        strokeLinejoin="round"
      />
      <path d="m7.5 9.8 1.8 1.8 3.2-3.4" strokeLinecap="round" strokeLinejoin="round" />
    </svg>
  );
}

/** C6: expand/collapse chevron (channel menu). */
export function ChevronIcon({ className }: IconProps) {
  return (
    <svg
      viewBox="0 0 20 20"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.8"
      className={className}
      aria-hidden="true"
    >
      <path d="m6 8 4 4 4-4" strokeLinecap="round" strokeLinejoin="round" />
    </svg>
  );
}

/** C6: copy (temp password, once-only display). */
export function CopyIcon({ className }: IconProps) {
  return (
    <svg
      viewBox="0 0 20 20"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.7"
      className={className}
      aria-hidden="true"
    >
      <rect x="7" y="7" width="10" height="10" rx="1.5" />
      <path d="M13 4.5V4a1.5 1.5 0 0 0-1.5-1.5h-7A1.5 1.5 0 0 0 3 4v7A1.5 1.5 0 0 0 4.5 12.5H5" strokeLinecap="round" />
    </svg>
  );
}

/** C8a: lightbulb (the feature/bug request queue). */
export function LightbulbIcon({ className }: IconProps) {
  return (
    <svg
      viewBox="0 0 20 20"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.7"
      className={className}
      aria-hidden="true"
    >
      <path
        d="M10 2.5a5.5 5.5 0 0 0-3.2 9.96c.55.42.9.93.9 1.54v.5h4.6v-.5c0-.61.35-1.12.9-1.54A5.5 5.5 0 0 0 10 2.5Z"
        strokeLinejoin="round"
      />
      <path d="M8 16h4M8.5 18h3" strokeLinecap="round" />
    </svg>
  );
}

/** C8b: bookmark (saved items). `filled` = the message is in the list. */
export function BookmarkIcon({ className, filled = false }: IconProps & { filled?: boolean }) {
  return (
    <svg
      viewBox="0 0 24 24"
      fill={filled ? "currentColor" : "none"}
      stroke="currentColor"
      strokeWidth="1.8"
      className={className}
      aria-hidden="true"
    >
      <path d="m19 21-7-4-7 4V5a2 2 0 0 1 2-2h10a2 2 0 0 1 2 2v16z" strokeLinejoin="round" />
    </svg>
  );
}

/** C8b: pushpin (channel pins, admin action). */
export function PinIcon({ className }: IconProps) {
  return (
    <svg
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.8"
      className={className}
      aria-hidden="true"
    >
      <path d="M12 17v5" strokeLinecap="round" />
      <path
        d="M9 10.76a2 2 0 0 1-1.11 1.79l-1.78.9A2 2 0 0 0 5 15.24V16a1 1 0 0 0 1 1h12a1 1 0 0 0 1-1v-.76a2 2 0 0 0-1.11-1.79l-1.78-.9A2 2 0 0 1 15 10.76V7a1 1 0 0 1 1-1 2 2 0 0 0 0-4H8a2 2 0 0 0 0 4 1 1 0 0 1 1 1z"
        strokeLinejoin="round"
      />
    </svg>
  );
}

/** C8b: download arrow (channel export). */
export function DownloadIcon({ className }: IconProps) {
  return (
    <svg
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.8"
      className={className}
      aria-hidden="true"
    >
      <path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4" strokeLinecap="round" />
      <path d="m7 10 5 5 5-5" strokeLinecap="round" strokeLinejoin="round" />
      <path d="M12 15V3" strokeLinecap="round" />
    </svg>
  );
}

/** C12a: magnifying glass (command palette search). */
export function SearchIcon({ className }: IconProps) {
  return (
    <svg
      viewBox="0 0 20 20"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.7"
      className={className}
      aria-hidden="true"
    >
      <circle cx="9" cy="9" r="5.5" />
      <path d="m13.2 13.2 3.8 3.8" strokeLinecap="round" />
    </svg>
  );
}

/** C12a: crescent moon (do-not-disturb). */
export function MoonIcon({ className }: IconProps) {
  return (
    <svg
      viewBox="0 0 20 20"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.7"
      className={className}
      aria-hidden="true"
    >
      <path d="M16.5 12.2A7 7 0 0 1 7.8 3.5a7 7 0 1 0 8.7 8.7Z" strokeLinejoin="round" />
    </svg>
  );
}

/** C11: microphone (voice huddles). */
export function MicIcon({ className }: IconProps) {
  return (
    <svg
      viewBox="0 0 20 20"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.7"
      className={className}
      aria-hidden="true"
    >
      <rect x="7.5" y="2.5" width="5" height="9" rx="2.5" />
      <path d="M5 9.5a5 5 0 0 0 10 0" strokeLinecap="round" />
      <path d="M10 14.5V17M7.5 17h5" strokeLinecap="round" />
    </svg>
  );
}

/** C11: microphone muted. */
export function MicOffIcon({ className }: IconProps) {
  return (
    <svg
      viewBox="0 0 20 20"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.7"
      className={className}
      aria-hidden="true"
    >
      <rect x="7.5" y="2.5" width="5" height="9" rx="2.5" />
      <path d="M5 9.5a5 5 0 0 0 10 0" strokeLinecap="round" />
      <path d="M10 14.5V17M7.5 17h5" strokeLinecap="round" />
      <path d="m3.5 3.5 13 13" strokeLinecap="round" />
    </svg>
  );
}
