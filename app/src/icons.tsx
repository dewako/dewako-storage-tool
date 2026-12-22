/** Line icons, one size and stroke, drawn in the colour of the text around them. */
const PATHS = {
  overview: "M3 12h4l2-6 4 12 2-6h6",
  table: "M3 5h18v14H3zM3 10h18M9 10v9",
  settings: "M4 7h10M18 7h2M4 17h2M10 17h10M16 4v6M8 14v6",
  info: "M12 3a9 9 0 1 1 0 18 9 9 0 0 1 0-18zM12 11v5M12 8h.01",
  test: "M5 19a9 9 0 1 1 14 0M12 14l4-4",
  map: "M4 4h6v6H4zM14 4h6v6h-6zM4 14h6v6H4zM14 14h6v6h-6z",
  hex: "M9 4 7 20M17 4l-2 16M4 9h17M3 15h17",
  backup: "M12 15V4M8 8l4-4 4 4M4 15v5h16v-5",
  archive: "M3 4h18v5H3zM5 9v11h14V9M10 13h4",
  restore: "M4 4v5h5M5 9a8 8 0 1 1-1 5",
  clone: "M9 9h11v11H9zM5 15H4V4h11v1",
  parts: "M3 6h18v12H3zM10 6v12M16 6v12",
  recover: "M11 4a7 7 0 1 1 0 14 7 7 0 0 1 0-14zM16 16l5 5",
  alert: "M6 16v-5a6 6 0 0 1 12 0v5l2 2H4zM10 21h4",
  sun: "M12 8a4 4 0 1 1 0 8 4 4 0 0 1 0-8zM12 2v2M12 20v2M2 12h2M20 12h2M5 5l1.5 1.5M17.5 17.5 19 19M19 5l-1.5 1.5M6.5 17.5 5 19",
  moon: "M20 14.5A8.5 8.5 0 0 1 9.5 4 8.5 8.5 0 1 0 20 14.5z",
  left: "M15 5l-7 7 7 7",
  right: "M9 5l7 7-7 7",
  folder: "M3 6h6l2 2h10v11H3z",
  file: "M6 3h8l4 4v14H6zM14 3v4h4",
  link: "M9 15l6-6M10 7l2-2a4 4 0 0 1 6 6l-2 2M14 17l-2 2a4 4 0 0 1-6-6l2-2",
};

export type IconName = keyof typeof PATHS;

export default function Icon({ name }: { name: IconName }) {
  return <svg className="icon" viewBox="0 0 24 24" aria-hidden="true"><path d={PATHS[name]} /></svg>;
}
