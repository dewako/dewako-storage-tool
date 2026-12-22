/** Builds the saved drive report: one self-contained HTML page that can be printed. */
export type Section = { title: string; head?: string[]; rows: (string | number)[][] };

/** The headline figures shown above the tables. */
export type Summary = {
  health: number | null;
  verdict: string;
  tiles: [string, string][];
  volumes: { name: string; used: number; text: string }[];
};

const escape = (v: string | number) =>
  String(v).replace(/[&<>"]/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" })[c]!);

const cells = (tag: string, row: (string | number)[]) =>
  `<tr>${row.map((v) => `<${tag}>${escape(v)}</${tag}>`).join("")}</tr>`;

const percent = (n: number) => Math.max(0, Math.min(100, Math.round(n)));
const tone = (health: number) => (health >= 90 ? "#12884a" : health >= 60 ? "#b87400" : "#c62f2f");

function ring(health: number | null): string {
  const value = health == null ? 0 : percent(health);
  return `<svg viewBox="0 0 120 120" width="150" height="150" role="img" aria-label="Health">
<circle cx="60" cy="60" r="50" fill="none" stroke="#e6e9f2" stroke-width="12"/>
<circle cx="60" cy="60" r="50" fill="none" stroke="${tone(value)}" stroke-width="12" stroke-linecap="round"
 pathLength="100" stroke-dasharray="${value} 100" transform="rotate(-90 60 60)"/>
<text x="60" y="68" text-anchor="middle" font-size="24" font-weight="700">${health == null ? "—" : value + "%"}</text></svg>`;
}

function overview(m: Summary): string {
  const tiles = m.tiles.map(([k, v]) => `<div class="tile"><span>${escape(k)}</span><b>${escape(v)}</b></div>`).join("");
  const volumes = m.volumes.map((v) =>
    `<div class="vol"><div><b>${escape(v.name)}</b><span>${escape(v.text)}</span></div>
<div class="track"><i style="width:${percent(v.used)}%"></i></div></div>`).join("");
  return `<section class="hero">${ring(m.health)}<div><h2>Health</h2><p>${escape(m.verdict)}</p></div></section>
<div class="tiles">${tiles}</div>${volumes ? `<section><h2>Space used</h2>${volumes}</section>` : ""}`;
}

/** The logo as an image tag, only when it really is a small picture's data address. */
const safeLogo = (logo?: string) =>
  logo && /^data:image\/(png|jpeg|gif|webp|svg\+xml);base64,[A-Za-z0-9+/=]+$/.test(logo) ? `<img src="${logo}" alt="">` : "";

/** Printed on a report: a company name and logo in the header, and a line at the foot. */
export type Brand = { company?: string; footer?: string; logo?: string };

export function reportHtml(title: string, made: string, sections: Section[], summary?: Summary, brand: Brand = {}): string {
  const body = sections.map((s) =>
    `<section><h2>${escape(s.title)}</h2><table>${s.head ? cells("th", s.head) : ""}${
      s.rows.map((r) => cells("td", r)).join("")}</table></section>`).join("");
  return `<!doctype html><html lang="en"><head><meta charset="utf-8"><title>${escape(title)}</title><style>
*{box-sizing:border-box;-webkit-print-color-adjust:exact;print-color-adjust:exact}
body{font:14px system-ui,sans-serif;margin:0;background:#f1f3f9;color:#1b2033}
header{background:linear-gradient(120deg,#1f4fd1,#7a3fd0);color:#fff;padding:28px 32px}
header .app{font-size:30px;font-weight:800}header p{margin:4px 0 0;opacity:.9}
main{max-width:900px;margin:0 auto;padding:24px}
section,.tile{background:#fff;border-radius:14px;box-shadow:0 2px 10px rgb(30 40 90/.08)}
section{padding:18px 20px;margin-bottom:16px}h2{margin:0 0 10px;font-size:16px;color:#2c3a8c}
.hero{display:flex;gap:24px;align-items:center;break-inside:avoid}
.tiles{display:grid;grid-template-columns:repeat(auto-fit,minmax(150px,1fr));gap:12px;margin-bottom:16px}
.tile{padding:14px;border-top:4px solid #4a63d8}.tile span{display:block;color:#666f8f}.tile b{font-size:21px}
.vol{margin:10px 0}.vol>div:first-child{display:flex;justify-content:space-between;gap:12px}
.track{height:10px;background:#e6e9f2;border-radius:6px;margin-top:4px;overflow:hidden}
.track i{display:block;height:100%;background:linear-gradient(90deg,#1f4fd1,#7a3fd0)}
table{width:100%;border-collapse:collapse}th,td{padding:7px 10px;text-align:left;border-bottom:1px solid #e6e9f2}
th{background:#eef0fb}tr:nth-child(even) td{background:#fafbfe}
header .brand{display:flex;align-items:center;gap:14px;margin-bottom:10px}header .brand img{max-height:48px;max-width:160px;background:#fff;border-radius:8px;padding:4px}
header .brand b{font-size:18px}footer{max-width:900px;margin:0 auto;padding:0 24px 24px;color:#666f8f;font-size:12px}
</style></head><body><header>${brand.company || brand.logo ? `<div class="brand">${safeLogo(brand.logo)}${brand.company ? `<b>${escape(brand.company)}</b>` : ""}</div>` : ""}<div class="app">Dewako Storage Suite</div>
<p>${escape(title)} · ${escape(made)}</p></header>
<main>${summary ? overview(summary) : ""}${body}</main>${brand.footer ? `<footer>${escape(brand.footer)}</footer>` : ""}</body></html>`;
}
