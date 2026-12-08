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
