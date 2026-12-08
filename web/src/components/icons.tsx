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
