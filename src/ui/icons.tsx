const PATHS = {
  folder: "M3 7.5A1.5 1.5 0 0 1 4.5 6h4.2l2 2.2h8.8A1.5 1.5 0 0 1 21 9.700v8.800a1.5 1.5 0 0 1-1.5 1.500h-15A1.5 1.5 0 0 1 3 18.500z",
  file: "M6 3.500h7.500L18.5 8.500v12H6zM13.5 3.500v5h5",
  special: "M9 7H6a3 3 0 0 0-3 3v4a3 3 0 0 0 3 3h3M15 7h3a3 3 0 0 1 3 3v4a3 3 0 0 1-3 3h-3M8 12h8",
  add: "M12 4v11M7.5 10.5 12 15l4.5-4.500M4 19.500h16",
  out: "M12 15V4M7.5 8.5 12 4l4.5 4.500M4 19.500h16",
  newFolder: "M3 7.500A1.5 1.5 0 0 1 4.5 6h4.200l2 2.200h8.800A1.5 1.5 0 0 1 21 9.700v8.800a1.5 1.5 0 0 1-1.5 1.500h-15A1.5 1.5 0 0 1 3 18.500zM12 11.500v5M9.5 14h5",
  rename: "M4 20h4L19 9l-4-4L4 16zM13 7l4 4",
  trash: "M5 7h14M10 7V4.500h4V7M7 7l.8 13h8.400L17 7",
  eject: "M6 14 12 6l6 8zM6 18.500h12",
  search: "M11 5a6 6 0 1 1 0 12 6 6 0 0 1 0-12zM15.5 15.5 20 20",
  up: "M15 5l-7 7 7 7",
  hidden: "M3 12s3.5-6 9-6 9 6 9 6-3.5 6-9 6-9-6-9-6zM12 9.500a2.5 2.5 0 1 1 0 5 2.5 2.5 0 0 1 0-5z",
  close: "M6 6l12 12M18 6 6 18",
  chevron: "M9 6l6 6-6 6",
} as const;

export type IconName = keyof typeof PATHS;

export function Icon({ name, size = 18 }: { name: IconName; size?: number }) {
  return (
    <svg className={`icon icon-${name}`} viewBox="0 0 24 24" width={size} height={size} aria-hidden="true">
      <path d={PATHS[name]} fill="none" stroke="currentColor" strokeWidth="1.7" strokeLinecap="round" strokeLinejoin="round" />
    </svg>
  );
}
