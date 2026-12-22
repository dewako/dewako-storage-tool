import { flushSync } from "react-dom";
import { waterFrames } from "./waterWipe";
import PixelBar from "./PixelBar";
import DriveStrip from "./DriveStrip";
import { useCallback, useEffect, useRef, useState } from "react";
import { clock, Popup, useElapsed } from "./backupShared";
import logoDark from "./assets/dewako-on-dark.svg";
import logoLight from "./assets/dewako-on-light.svg";
import Icon, { IconName } from "./icons";
import { invoke } from "@tauri-apps/api/core";
import { save } from "@tauri-apps/plugin-dialog";
import { reportHtml, Section, Summary } from "./report";
import { isPermissionGranted, requestPermission, sendNotification } from "@tauri-apps/plugin-notification";
import { identity, useIdentity } from "./identity";
import { Alert, findAlerts, Limits, newAlerts } from "./alerts";
import { currentSettings, exportBundle, historySpacing, importBundle, inQuietHours, keepLog, latestSlot, pruneHistory, readSettings, reminderDue, Settings } from "./settings";
import { driveKey, DriveOptions, readDriveOptions, withOption } from "./driveOptions";
import { busyCount, onBusy } from "./busy";
import { dateTime, degrees, setUnits, sized, temp, unitLabel } from "./units";
import { listen } from "@tauri-apps/api/event";
import { open as openFile } from "@tauri-apps/plugin-dialog";
import SettingsScreen from "./SettingsScreen";
import Recovery from "./Recovery";
import { HexView, SurfaceMap } from "./Imaging";
import { CloneDrive } from "./Clone";
import Partitions from "./Partitions";
import SpeedTest from "./SpeedTest";
import Backup from "./Backup";
import Archives from "./Archives";
import Restore from "./Restore";
import "./App.css";

type Volume = { letter: string; label: string; fs: string; size: number; free: number };
type Drive = {
  id: number; name: string; media: string; bus: string; size: number;
  status: string; serial: string; firmware: string; volumes: Volume[];
  /** The USB adapter's name, once the drive behind it has given its own. */
  adapter?: string;
};
type Attribute = {
  id: number; name: string; value: number; worst: number; thresh?: number;
  raw: { string: string; value: number }; when_failed?: string;
};
type Smart = {
  identity?: { model: string | null; serial: string | null; firmware: string | null; rotation_rate: number | null };
  health: { percent: number; reasons: string[] };
  temperature: number | null; power_on_hours: number | null; bytes_written: number | null;
  attributes: Attribute[];
  passed: boolean;
  self_test: {
    running: boolean; remaining: number | null; status: string | null;
    short_minutes: number | null; extended_minutes: number | null;
    log: { kind: string; result: string; hours: number | null }[];
  };
};
type LogEntry = Alert & { t: number; drive: string };
type Reading = { smart?: Smart; error?: string; skipped?: boolean; reading?: boolean };
type Point = { t: number; c: number };

const size = (b: number) => sized(b, () => (b >= 1e12 ? `${(b / 1e12).toFixed(1)} TB` : `${Math.round(b / 1e9)} GB`), 0);
const grade = (p: number) =>
  p >= 95 ? { color: "var(--good)", fill: "var(--lime)", label: "Excellent" }
    : p >= 80 ? { color: "var(--good)", fill: "var(--lime)", label: "Good" }
      : p >= 60 ? { color: "var(--warn)", fill: "var(--gold)", label: "Fair" }
        : p >= 30 ? { color: "var(--warn)", fill: "var(--gold)", label: "Poor" }
          : { color: "var(--crit)", fill: "var(--crit)", label: "Bad" };

/** Behind a USB adapter Windows names only the adapter; the drive's own answer replaces it. */
function named(d: Drive, s?: Smart): Drive {
  const own = s?.identity;
  if (d.bus !== "USB" || !own?.model) return d;
  return {
    ...d, adapter: d.name, name: own.model, serial: own.serial ?? d.serial, firmware: own.firmware ?? d.firmware,
    media: own.rotation_rate === 0 ? "SSD" : own.rotation_rate ? "HDD" : d.media,
  };
}

const historyKey = (d: Drive) => `temp:${d.serial || d.name}`;
function history(d: Drive): Point[] {
  try {
    return JSON.parse(localStorage.getItem(historyKey(d)) ?? "[]");
  } catch {
    return [];
  }
}

function stored<T>(key: string, fallback: T): T {
  try {
    return JSON.parse(localStorage.getItem(key) ?? "null") ?? fallback;
  } catch {
    return fallback;
  }
}

function alertsFor(d: Drive, s: Smart | undefined, limits: Limits): Alert[] {
  return findAlerts({
    health: s?.health.percent,
    temperature: s?.temperature,
    passed: s?.passed,
    badSectors: s?.attributes
      .filter((a) => [5, 197, 198].includes(a.id))
      .reduce((n, a) => n + a.raw.value, 0),
    volumes: d.volumes,
    lastTest: s?.self_test.log[0] && { result: s.self_test.log[0].result, hours: s.self_test.log[0].hours },
  }, limits);
}

async function notify(title: string, body: string) {
  // WinPE has no notification service: alerts stay on screen only.
  if ((await identity().catch(() => null))?.winpe) return;
  const allowed = (await isPermissionGranted()) || (await requestPermission()) === "granted";
  if (allowed) sendNotification({ title, body });
}

/** Records and announces problems that were not active at the last reading. */
function raiseAlerts(d: Drive, s: Smart, settings: Settings, popups: boolean) {
  const key = `alerts:${d.serial || d.name}`;
  const current = alertsFor(d, s, settings);
  const fresh = newAlerts(current, stored<string[]>(key, []));
  localStorage.setItem(key, JSON.stringify(current.map((a) => a.key)));
  // A problem that is still there is announced again after the hours chosen in Settings.
  const now = Date.now();
  const noted = stored<Record<string, number>>(`${key}:announced`, {});
  const due = current.filter((a) => !fresh.includes(a) && reminderDue(noted[a.key], settings.remindHours, now));
  const announced: Record<string, number> = {};
  for (const a of current) if (noted[a.key] !== undefined) announced[a.key] = noted[a.key];
  for (const a of [...fresh, ...due]) announced[a.key] = now;
  localStorage.setItem(`${key}:announced`, JSON.stringify(announced));
  if (fresh.length) {
    const entries = fresh.map((a) => ({ ...a, t: now, drive: d.name }));
    localStorage.setItem("alertLog", JSON.stringify(keepLog([...entries, ...stored<LogEntry[]>("alertLog", [])], settings.alertLogDays, now)));
  }
  if (popups) {
    fresh.forEach((a) => notify(d.name, a.text).catch(console.error));
    due.forEach((a) => notify(d.name, `Still active: ${a.text}`).catch(console.error));
  }
}

function SelfTest({ drive, reading, onChange }: { drive: Drive; reading?: Reading; onChange: () => void }) {
  const [message, setMessage] = useState("");
  const [sending, setSending] = useState(false);
  const t = reading?.smart?.self_test;
  const testSeconds = useElapsed(!!t?.running);
  if (!t) {
    return (
      <div className="card">
        <h2>Drive self-test</h2>
        {reading?.error ?? (reading?.skipped && !reading.reading
          ? "This USB drive has given no health data: try reading it on the Overview tab. The speed test below works without it."
          : "Reading…")}
      </div>
    );
  }

  async function send(action: "short" | "long" | "abort") {
    setSending(true);
    setMessage("");
    try {
      await invoke("self_test", { id: drive.id, action });
      setMessage(action === "abort" ? "Abort sent." : "Test started. The drive runs it in the background.");
      onChange();
    } catch (e) {
      setMessage(String(e));
    } finally {
      setSending(false);
    }
  }
  const minutes = (m: number | null) => (m ? ` (about ${m} min)` : "");

  return (
    <>
      <div className="card">
        <h2>Drive self-test</h2>
        <small>Built into the drive. It does not erase files, but the drive may respond more slowly.</small>
        <div className="row">
          <button disabled={sending || t.running} onClick={() => send("short")}>Short test{minutes(t.short_minutes)}</button>
          <button disabled={sending || t.running} onClick={() => send("long")}>Extended test{minutes(t.extended_minutes)}</button>
          <button disabled={sending || !t.running} onClick={() => send("abort")}>Abort</button>
        </div>
        <div>
          {t.running
            ? `Running${t.remaining != null ? `, ${t.remaining}% remaining` : ""} · ${clock(testSeconds)} so far.`
            : t.status ? `Last status: ${t.status}.` : "No test is running."}
        </div>
        {t.running && <PixelBar task live value={t.remaining != null ? 100 - t.remaining : null} label="Self-test" />}
        {message && <small>{message}</small>}
      </div>
    </>
  );
}

/** The tests the drive has run, shown below the speed test. */
function TestHistory({ reading }: { reading?: Reading }) {
  const t = reading?.smart?.self_test;
  if (!t) return null;
  return (
    <div className="card">
      <h2>Test history</h2>
      {t.log.length ? (
        <table>
          <thead><tr><th>Type</th><th>Result</th><th>At power-on hour</th></tr></thead>
          <tbody>
            {t.log.map((e, i) => <tr key={i}><td>{e.kind}</td><td>{e.result}</td><td>{e.hours ?? "—"}</td></tr>)}
          </tbody>
        </table>
      ) : <small>The drive has no recorded tests.</small>}
    </div>
  );
}

function Alerts({ active, logDays }: { active: { drive: string; alert: Alert }[]; logDays: number }) {
  const log = keepLog(stored<LogEntry[]>("alertLog", []), logDays);
  const mark = (a: Alert) => (
    <b style={{ color: a.level === "crit" ? "var(--crit)" : "var(--warn)" }}>
      {a.level === "crit" ? "✕ Critical" : "! Warning"}
    </b>
  );

  return (
    <>
      <div className="card">
        <h2>Active now (all drives)</h2>
        {active.length ? (
          <table><tbody>
            {active.map(({ drive, alert }) => (
              <tr key={drive + alert.key}><td>{mark(alert)}</td><td>{drive}</td><td>{alert.text}</td></tr>
            ))}
          </tbody></table>
        ) : <small>No active alerts.</small>}
      </div>
      <div className="card">
        <h2>Alert history</h2>
        {log.length ? (
          <table><tbody>
            {log.map((e, i) => (
              <tr key={i}><td>{dateTime(e.t)}</td><td>{mark(e)}</td><td>{e.drive}</td><td>{e.text}</td></tr>
            ))}
          </tbody></table>
        ) : <small>Nothing recorded yet.</small>}
      </div>
    </>
  );
}

function Tile({ label, value, fill }: { label: string; value: string; fill?: number }) {
  return (
    <div className="card stat">
      <span>{label}</span>
      <div className="val">{value}</div>
      {fill !== undefined && <PixelBar value={fill} label={`${label} used`} />}
    </div>
  );
}

function TempChart({ points }: { points: Point[] }) {
  if (points.length < 2) return <small>The graph appears after two temperature readings.</small>;
  const W = 800, H = 180, lo = 20, hi = Math.max(70, ...points.map((p) => p.c));
  const x = (i: number) => 34 + (i * (W - 44)) / (points.length - 1);
  const y = (c: number) => 10 + ((hi - c) * (H - 34)) / (hi - lo);
  const when = (p: Point) => dateTime(p.t);
  return (
    <svg viewBox={`0 0 ${W} ${H}`}>
      {[lo, (lo + hi) / 2, hi].map((g) => (
        <g key={g}>
          <line x1="34" x2={W - 10} y1={y(g)} y2={y(g)} stroke="var(--line)" />
          <text x="0" y={y(g) + 4}>{degrees(g)}</text>
        </g>
      ))}
      <polyline fill="none" stroke="var(--accent)" strokeWidth="1.5"
        points={points.map((p, i) => `${x(i)},${y(p.c)}`).join(" ")} />
      {points.map((p, i) => (
        <circle key={p.t} cx={x(i)} cy={y(p.c)} r="6" fill="transparent">
          <title>{`${when(p)}: ${temp(p.c)}`}</title>
        </circle>
      ))}
      <text x="34" y={H - 4}>{when(points[0])}</text>
      <text x={W - 10} y={H - 4} textAnchor="end">{when(points[points.length - 1])}</text>
    </svg>
  );
}

const attributeStatus = (a: Attribute) =>
  a.when_failed ? "✕ Failed" : a.thresh === undefined ? "Not checked" : "✓ OK";

/** Attribute IDs are written in hex, as drive tools usually show them. */
const hexId = (id: number) => id.toString(16).toUpperCase().padStart(2, "0");

function reportSections(drive: Drive, reading?: Reading): Section[] {
  const s = reading?.smart;
  const sections: Section[] = [
    { title: "Drive", rows: [
      ["Model", drive.name], ["Type", drive.media], ["Interface", drive.bus], ["Capacity", size(drive.size)],
      ["Serial number", drive.serial || "—"], ["Firmware", drive.firmware || "—"], ["Windows status", drive.status || "—"],
    ] },
    { title: "Volumes", head: ["Letter", "Label", "File system", "Size", "Free"],
      rows: drive.volumes.map((v) => [v.letter, v.label, v.fs, size(v.size), size(v.free)]) },
  ];
  if (!s) {
    sections.push({ title: "Health", rows: [["Not available", reading?.error ?? "Not read yet"]] });
    return sections;
  }
  sections.push({ title: "Health", rows: [
    ["Health (this app's own score)", `${s.health.percent}%`],
    ["Reasons", s.health.reasons.join("; ") || "No warning signs found"],
    ["Drive's own verdict", s.passed ? "Passed" : "Failing"],
    ["Temperature", s.temperature != null ? temp(s.temperature) : "—"],
    ["Power-on hours", s.power_on_hours ?? "—"],
    ["Total written", s.bytes_written != null ? size(s.bytes_written) : "—"],
  ] });
  if (s.attributes.length) {
    sections.push({ title: "S.M.A.R.T. attributes",
      head: ["ID", "Attribute", "Current", "Worst", "Threshold", "Raw", "Status"],
      rows: s.attributes.map((a) => [hexId(a.id), a.name.replace(/_/g, " "), a.value, a.worst, a.thresh ?? "—",
        a.raw.string, attributeStatus(a)]) });
  }
  if (s.self_test.log.length) {
    sections.push({ title: "Self-test history", head: ["Type", "Result", "At power-on hour"],
      rows: s.self_test.log.map((e) => [e.kind, e.result, e.hours ?? "—"]) });
  }
  return sections;
}

function reportSummary(drive: Drive, reading?: Reading): Summary {
  const s = reading?.smart;
  return {
    health: s?.health.percent ?? null,
    verdict: s ? `${grade(s.health.percent).label}. ${s.health.reasons.join("; ") || "No warning signs found"}.`
      : `Not available: ${reading?.error ?? "not read yet"}`,
    tiles: [
      ["Capacity", size(drive.size)],
      ["Temperature", s?.temperature != null ? temp(s.temperature) : "—"],
      ["Power-on time", s?.power_on_hours != null ? `${Math.floor(s.power_on_hours / 24)} days` : "—"],
      ["Total written", s?.bytes_written != null ? size(s.bytes_written) : "—"],
    ],
    volumes: drive.volumes.filter((v) => v.size > 0).map((v) => ({
      name: `${v.letter} ${v.label}`, used: ((v.size - v.free) / v.size) * 100,
      text: `${size(v.free)} free of ${size(v.size)}`,
    })),
  };
}

function SaveReport({ drive, reading }: { drive: Drive; reading?: Reading }) {
  const [message, setMessage] = useState("");
  async function write() {
    setMessage("");
    try {
      const day = new Date().toISOString().slice(0, 10);
      const path = await save({
        title: "Save drive report",
        defaultPath: `${drive.name.replace(/[^\w-]+/g, "_")}_${day}.html`,
        filters: [{ name: "Web page", extensions: ["html"] }],
      });
      if (!path) return;
      const html = reportHtml(`Drive report: ${drive.name}`, dateTime(Date.now()), reportSections(drive, reading),
        reportSummary(drive, reading),
        { company: currentSettings().reportCompany, footer: currentSettings().reportFooter, logo: currentSettings().reportLogo });
      await invoke("save_report", { path, html });
      setMessage(`Saved to ${path}`);
    } catch (e) {
      setMessage(String(e));
    }
  }
  return (
    <div className="row">
      <button disabled={!reading} onClick={write}>Save drive report…</button>
      {message && <small>{message}</small>}
    </div>
  );
}

function Overview({ drive, reading, onRead }: { drive: Drive; reading?: Reading; onRead: () => void }) {
  const s = reading?.smart;
  const g = s && grade(s.health.percent);
  const volumes = drive.volumes.filter((v) => v.size > 0);
  return (
    <>
      <div className="card health">
        <div className="big">{s ? <>{s.health.percent}<small>%</small></> : "—"}</div>
        <div>
          {s && g ? (
            <>
              <div className="verdict" style={{ color: g.color }}>{g.label}</div>
              <div className="muted">
                {s.health.reasons.length ? s.health.reasons.join("; ") : "No warning signs found"}
              </div>
            </>
          ) : reading?.skipped ? (
            <>
              <div className="verdict">Health not read</div>
              <div className="muted">
                This USB drive did not answer the standard health query. Trying the other adapter
                types can reset some drives.
              </div>
              <button disabled={reading.reading} onClick={onRead}>
                {reading.reading ? "Reading…" : "Read health data once"}
              </button>
            </>
          ) : (
            <div className="muted">{reading?.error ? `Detailed health unavailable: ${reading.error}` : "Reading SMART data…"}</div>
          )}
          {drive.status && <small>Windows reports this drive as {drive.status}.</small>}
          <div className="ticks" aria-hidden="true">
            {Array.from({ length: 50 }, (_, i) => (
              <i key={i} style={g && s && i < s.health.percent / 2 ? { background: g.fill } : undefined} />
            ))}
          </div>
        </div>
      </div>
      <div className="stats">
        <Tile label="Temperature" value={s?.temperature != null ? temp(s.temperature) : "—"} />
        <Tile label="Power-on time"
          value={s?.power_on_hours != null ? `${Math.floor(s.power_on_hours / 24)} days` : "—"} />
        <Tile label="Total written" value={s?.bytes_written != null ? size(s.bytes_written) : "—"} />
        <Tile label="Capacity" value={size(drive.size)} />
      </div>
      <div className="two">
        <div className="card">
          <h2>Temperature history, {unitLabel()}</h2>
          <TempChart points={history(drive)} />
        </div>
        <div className="card">
          <h2>Volumes</h2>
          {volumes.length ? volumes.map((v) => (
            <div className="vol" key={v.letter}>
              <span>{v.letter} {v.label}</span>
              <small>{size(v.free)} free of {size(v.size)}</small>
              <PixelBar value={((v.size - v.free) / v.size) * 100} label={`${v.letter} used space`} />
            </div>
          )) : <small>No volumes with a drive letter.</small>}
        </div>
      </div>
    </>
  );
}

function SmartTable({ reading }: { reading?: Reading }) {
  const rows = reading?.smart?.attributes ?? [];
  if (!rows.length) {
    return (
      <div className="card">
        <h2>S.M.A.R.T.</h2>
        {reading?.error ?? (reading?.smart ? "This drive type has no ATA attribute table."
          : reading?.skipped ? "This USB drive has given no health data: try reading it on the Overview tab." : "Reading…")}
      </div>
    );
  }
  return (
    <div className="card">
      <h2>S.M.A.R.T.</h2>
      <table>
        <thead>
          <tr><th>ID</th><th>Attribute</th><th>Current</th><th>Worst</th><th>Threshold</th><th>Raw</th><th>Status</th></tr>
        </thead>
        <tbody>
          {rows.map((a) => (
            <tr key={a.id}>
              <td>{hexId(a.id)}</td>
              <td>{a.name.replace(/_/g, " ")}</td>
              <td>{a.value}</td><td>{a.worst}</td><td>{a.thresh ?? "—"}</td><td>{a.raw.string}</td>
              <td>{attributeStatus(a)}</td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

type Detail = { title: string; rows: [string, string][] };

function Details({ section }: { section: Detail }) {
  return (
    <div className="card">
      <h2>{section.title}</h2>
      <table className="facts"><tbody>{section.rows.map(([k, v]) => <tr key={k}><th>{k}</th><td>{v || "—"}</td></tr>)}</tbody></table>
    </div>
  );
}

function Information({ drive, reading }: { drive: Drive; reading?: Reading }) {
  const [sections, setSections] = useState<Detail[]>([]);
  const [error, setError] = useState("");
  // A USB drive can be asked for more once it has answered the health query.
  const answered = !!reading?.smart;
  useEffect(() => {
    let current = true;
    setError("");
    invoke<Detail[]>("drive_details", { id: drive.id })
      .then((s) => current && setSections(s))
      .catch((e) => current && setError(String(e)));
    return () => { current = false; };
  }, [drive.id, answered]);
  // What the drive list already knows, until the full answer is in.
  const summary: Detail = sections[0] ?? { title: "Summary", rows: [
    ["Model", drive.name], ["Type", drive.media], ["Interface", drive.bus], ["Capacity", size(drive.size)],
    ["Serial number", drive.serial], ["Firmware", drive.firmware],
  ] };
  return (
    <>
      <Details section={summary} />
      {!sections.length && <small>{error || "Reading the drive's details…"}</small>}
      <div className="stats">
        {drive.volumes.map((v) => (
          <Tile key={v.letter} label={`${v.letter} ${v.label} (${v.fs})`} value={`${size(v.free)} free`}
            fill={v.size ? ((v.size - v.free) / v.size) * 100 : 0} />
        ))}
      </div>
      <SmartTable reading={reading} />
      {sections.slice(1).map((s) => <Details key={s.title} section={s} />)}
    </>
  );
}

const TABS = ["Overview", "S.M.A.R.T.", "Information", "Self-test", "Alerts", "Recovery", "Clone", "Hex view", "Surface map", "Partitions", "Backup", "Archives", "Restore", "Settings"];
const ICONS: IconName[] = ["overview", "table", "info", "test", "alert", "recover", "clone", "hex", "map", "parts", "backup", "archive", "restore", "settings"];
/** The sidebar: which tabs, by number, sit under which heading. */
const GROUPS: [string, number[]][] = [["Drive", [0, 2, 3, 8, 7]], ["Protect", [10, 11, 12, 6]], ["Manage", [9, 5, 4, 13]]];
/** Tabs that work on the chosen drive, so they show the drive strip. The others list disks themselves. */
const PER_DRIVE = [0, 2, 3, 5, 6, 7, 8];

/** Light or dark, as one switch. Until it is used, the app follows Windows. */
function ThemeSwitch({ theme, onChange }: { theme: string; onChange: (t: string, x: number, y: number) => void }) {
  const [system, setSystem] = useState(() => matchMedia("(prefers-color-scheme: dark)").matches);
  useEffect(() => {
    const query = matchMedia("(prefers-color-scheme: dark)");
    const change = () => setSystem(query.matches);
    query.addEventListener("change", change);
    return () => query.removeEventListener("change", change);
  }, []);
  const dark = theme === "system" ? system : theme === "dark";
  return (
    <button type="button" role="switch" aria-checked={dark} className="mode" aria-label="Dark mode" onClick={(e) => {
      // The water is poured where the switch's knob is.
      const knob = e.currentTarget.querySelector(".knob")!.getBoundingClientRect();
      onChange(dark ? "light" : "dark", knob.x + knob.width / 2, knob.y + knob.height / 2);
    }}>
      <span className="swap" aria-hidden="true">
        <Icon name="sun" />
        <Icon name="moon" />
      </span>
      {dark ? "Dark mode" : "Light mode"}
      <span className="knob" aria-hidden="true" />
    </button>
  );
}

export default function App() {
  const [drives, setDrives] = useState<Drive[]>([]);
  const [readings, setReadings] = useState<Record<number, Reading>>({});
  const [selected, setSelected] = useState(0);
  const [tab, setTab] = useState(() => {
    const last = stored<number>("lastTab", 0);
    return currentSettings().reopenLast && Number.isInteger(last) && last >= 0 && last < TABS.length ? last : 0;
  });
  const [driveOpts, setDriveOpts] = useState<DriveOptions>(() => readDriveOptions(stored<unknown>("driveOptions", {})));
  const driveOptsRef = useRef(driveOpts);
  driveOptsRef.current = driveOpts;
  const ident = useIdentity();
  const [about, setAbout] = useState(false);
  const [restoreArchive, setRestoreArchive] = useState("");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(true);
  const [settings, setSettings] = useState<Settings>(() => readSettings(stored<unknown>("settings", {})));
  const settingsRef = useRef(settings);
  const reading = useRef(false);
  settingsRef.current = settings;

  const [theme, setTheme] = useState(() => stored<string>("theme", "system"));
  useEffect(() => {
    document.documentElement.dataset.theme = theme;
    localStorage.setItem("theme", JSON.stringify(theme));
  }, [theme]);

  /** A change made with the switch pours the new colours out from it, unless motion is turned down. */
  function pourTo(next: string, x: number, y: number) {
    const still = settingsRef.current.reduceMotion;
    const apply = () => {
      flushSync(() => setTheme(next));
      // Set here as well, so the new picture is already in the new colours when it is taken.
      document.documentElement.dataset.theme = next;
    };
    if (still || !document.startViewTransition || matchMedia("(prefers-reduced-motion: reduce)").matches) return apply();
    document.startViewTransition(apply).ready.then(() => {
      document.documentElement.animate({ clipPath: waterFrames(x, y, innerWidth, innerHeight) },
        { duration: 1400, fill: "both", pseudoElement: "::view-transition-new(root)" });
    }, () => {}); // A second click skips the first pour; there is nothing to animate then.
  }

  function saveSettings(next: Settings) {
    localStorage.setItem("settings", JSON.stringify(next));
    setSettings(next);
  }

  const refresh = useCallback(async () => {
    // Overlapping reads would raise the same alert twice, so run once more afterwards.
    if (reading.current) {
      again.current = true;
      return;
    }
    reading.current = true;
    setBusy(true);
    try {
      const list = await invoke<Drive[]>("list_drives");
      setDrives(list);
      setError("");
      await Promise.all(list.map(async (d) => {
        // Health queries go through the USB adapter, and some adapters reset the drive over
        // them. A USB drive is asked once when it appears.
        const usb = d.bus === "USB";
        if (usb) {
          if (asked.current.has(d.id)) return;
          asked.current.add(d.id);
          // Left alone until the user asks, when the setting says so.
          if (!settingsRef.current.usbAuto) {
            setReadings((all) => ({ ...all, [d.id]: { skipped: true } }));
            return;
          }
        }
        let result: Reading;
        try {
          result = { smart: await invoke<Smart>("read_smart", { id: d.id, quiet: usb }) };
        } catch (e) {
          result = { error: String(e) };
          if (usb && settingsRef.current.usbWide) {
            // The standard query and the chip's own got no answer: the wider search is made once
            // as well, so that no USB drive is left without its health. It is cut short if the
            // adapter stops answering. Failing that, the button asks again.
            try {
              result = { smart: await invoke<Smart>("read_smart", { id: d.id, quiet: false }) };
            } catch {
              result = { skipped: true };
            }
          } else if (usb) {
            result = { skipped: true };
          }
        }
        const c = result.smart?.temperature;
        const own = named(d, result.smart);
        if (result.smart && !driveOptsRef.current[driveKey(own)]?.mute) {
          const s = settingsRef.current;
          raiseAlerts(own, result.smart, s, s.popups && !inQuietHours(s, new Date().getHours()));
        }
        // Self-test polling is faster; still keep one temperature point per minute.
        const days = settingsRef.current.historyDays;
        if (c != null && Date.now() - (history(own).slice(-1)[0]?.t ?? 0) > historySpacing(days)) {
          localStorage.setItem(historyKey(own), JSON.stringify(pruneHistory([...history(own), { t: Date.now(), c }], days)));
        }
        setReadings((all) => ({ ...all, [d.id]: result }));
        // Lists made while the drive was being read know only its adapter's name.
        if (usb && result.smart?.identity?.model) window.dispatchEvent(new Event("drives-changed"));
      }));
    } catch (e) {
      setError(String(e));
    } finally {
      reading.current = false;
      setBusy(false);
      if (again.current) {
        again.current = false;
        refresh();
      }
    }
  }, []);

  const again = useRef(false);
  /** USB drives already asked for health since they were plugged in. */
  const asked = useRef(new Set<number>());
  const [plugged, setPlugged] = useState("");

  // A USB drive's health, read once because the user asked; refreshes keep this answer.
  const readOnce = useCallback(async (d: Drive) => {
    setReadings((all) => ({ ...all, [d.id]: { skipped: true, reading: true } }));
    let result: Reading;
    try {
      result = { smart: await invoke<Smart>("read_smart", { id: d.id }) };
    } catch (e) {
      result = { error: String(e) };
    }
    setReadings((all) => ({ ...all, [d.id]: result }));
    if (result.smart?.identity?.model) window.dispatchEvent(new Event("drives-changed")); // as above
  }, []);

  // Notice drives being plugged in or removed within about half a second.
  useEffect(() => {
    let last: [number, number] | undefined;
    let timer = 0;
    let stopped = false;
    async function watch() {
      try {
        const now = await invoke<[number, number]>("drive_signature");
        if (last && (now[0] !== last[0] || now[1] !== last[1])) {
          const added = (now[0] & ~last[0]) || (now[1] & ~last[1]);
          const removed = (last[0] & ~now[0]) || (last[1] & ~now[1]);
          setPlugged(added ? "Drive connected" : removed ? "Drive removed" : "Drives changed");
          // A removed disk's number can be reused, so its old reading must go.
          const present = now[0];
          asked.current.forEach((id) => { if (!((present >>> id) & 1)) asked.current.delete(id); });
          setReadings((all) => Object.fromEntries(
            Object.entries(all).filter(([id]) => (present >>> Number(id)) & 1),
          ));
          refresh();
          window.dispatchEvent(new Event("drives-changed"));
        }
        last = now;
      } catch (e) {
        console.error(e);
      }
      if (!stopped) timer = window.setTimeout(watch, 500);
    }
    watch();
    return () => {
      stopped = true;
      clearTimeout(timer);
    };
  }, [refresh]);

  useEffect(() => {
    if (!plugged) return;
    const timer = setTimeout(() => setPlugged(""), 3000);
    return () => clearTimeout(timer);
  }, [plugged]);

  const testing = Object.values(readings).some((r) => r.smart?.self_test.running);

  const every = testing ? 10_000 : settings.pollSeconds * 1000;
  useEffect(() => {
    refresh();
    if (!every) return;
    const timer = setInterval(refresh, every);
    return () => clearInterval(timer);
  }, [refresh, every]);

  useEffect(() => {
    const root = document.documentElement;
    root.style.zoom = String(settings.textSize / 100);
    root.style.setProperty("--zoom", String(settings.textSize / 100));
    root.dataset.density = settings.compact ? "compact" : "roomy";
  }, [settings.textSize, settings.compact]);

  useEffect(() => {
    document.documentElement.dataset.motion = settings.reduceMotion ? "reduced" : "full";
  }, [settings.reduceMotion]);

  setUnits({ fahrenheit: settings.fahrenheit, sizes: settings.sizeUnits, isoDates: settings.isoDates });
  const everyDrive = drives.map((d) => named(d, readings[d.id]?.smart));
  // The user's own names and choices to hide a drive or silence its alerts, from Settings.
  const called = (d: Drive) => driveOpts[driveKey(d)]?.nickname || d.name;
  const shown = everyDrive.filter((d) => !driveOpts[driveKey(d)]?.hidden).map((d) => ({ ...d, name: called(d) }));
  const drive = shown.find((d) => d.id === selected) ?? shown[0];
  const active = everyDrive.filter((d) => !driveOpts[driveKey(d)]?.mute).flatMap((d) =>
    alertsFor(d, readings[d.id]?.smart, settings).map((alert) => ({ drive: called(d), alert })));

  useEffect(() => {
    // Every screen then shows the name chosen here, not only the drive strip.
    everyDrive.forEach((d) => invoke("set_nickname", { id: d.id, name: driveOpts[driveKey(d)]?.nickname ?? "" }).catch(() => {}));
    window.dispatchEvent(new Event("drives-changed"));
  }, [driveOpts, everyDrive.map((d) => `${d.id}:${driveKey(d)}`).join("|")]);

  const restored = useRef(false);
  useEffect(() => {
    if (restored.current || !everyDrive.length) return;
    restored.current = true;
    const last = everyDrive.find((d) => driveKey(d) === stored<string>("lastDrive", ""));
    if (settings.reopenLast && last) setSelected(last.id);
  }, [everyDrive.length]);
  useEffect(() => { localStorage.setItem("lastTab", JSON.stringify(tab)); }, [tab]);
  useEffect(() => { if (drive) localStorage.setItem("lastDrive", JSON.stringify(driveKey(drive))); }, [drive?.id]);

  // The notification-area icon, and a window left hidden when Windows started the app.
  useEffect(() => {
    invoke("set_tray", { on: settings.trayMode }).catch(() => {});
  }, [settings.trayMode]);
  useEffect(() => {
    invoke<boolean>("launched_hidden").then((hidden) => {
      // Started hidden for the notification area, which is off now: show the window.
      if (hidden && !settingsRef.current.trayMode) invoke("show_window").catch(() => {});
    }).catch(() => {});
  }, []);

  // Short self-tests of every drive on the schedule chosen in Settings, while the app is running.
  const everyDriveRef = useRef(everyDrive);
  everyDriveRef.current = everyDrive;
  const readingsRef = useRef(readings);
  readingsRef.current = readings;
  useEffect(() => {
    const check = () => {
      const s = settingsRef.current;
      if (s.scheduleChecks === "off") return;
      const slot = latestSlot(new Date(), s.scheduleChecks, s.scheduleHour);
      const last = stored<number>("scheduledAt", 0);
      if (last >= slot) return;
      // Not started yet: the drives must have been read, so that there is something to test.
      if (!everyDriveRef.current.length || Object.keys(readingsRef.current).length === 0) return;
      localStorage.setItem("scheduledAt", JSON.stringify(Date.now()));
      everyDriveRef.current.forEach((d) => {
        const t = readingsRef.current[d.id]?.smart?.self_test;
        if (t && !t.running) invoke("self_test", { id: d.id, action: "short" }).catch(() => {});
      });
    };
    check();
    const timer = setInterval(check, 60_000);
    return () => clearInterval(timer);
  }, []);

  // While a backup, restore or clone runs: Windows stays awake, and closing the window asks first.
  useEffect(() => {
    const apply = (n: number) => {
      invoke("keep_awake", { on: n > 0 && settingsRef.current.keepAwake }).catch(() => {});
      invoke("hold_close", { on: n > 0 && settingsRef.current.confirmQuit }).catch(() => {});
    };
    const off = onBusy(apply);
    const held = listen("close-held", () => {
      if (window.confirm("A backup, restore or clone is still running. Closing now stops it and may leave a partly written result.\n\nClose the app anyway?")) {
        invoke("quit_app").catch(() => {});
      }
    });
    return () => { off(); held.then((f) => f()).catch(() => {}); };
  }, []);
  useEffect(() => {
    const n = busyCount();
    invoke("keep_awake", { on: n > 0 && settings.keepAwake }).catch(() => {});
    invoke("hold_close", { on: n > 0 && settings.confirmQuit }).catch(() => {});
  }, [settings.keepAwake, settings.confirmQuit]);

  return (
    <div className={tab >= 9 ? "shell still" : "shell"}>
      <div className="toast" role="status">{plugged && <span key={plugged}>{plugged}</span>}</div>
      <aside>
        <h1 className="brand" aria-label="Dewako Storage Suite">
          <img className="on-dark" src={logoDark} alt="Dewako" />
          <img className="on-light" src={logoLight} alt="Dewako" />
          <span>Storage Suite</span>
        </h1>
        {ident && <small className="edition" title={ident.data_dir.Ok ? `Logs and journals: ${ident.data_dir.Ok}` : ident.data_dir.Err}>
          v{ident.version} · {ident.winpe ? "Recovery Environment (WinPE)" : "Windows"}
          {ident.winpe && !ident.data_dir.Ok && <b className="sev-error"> · no log folder chosen</b>}
        </small>}
        <nav>
          {GROUPS.map(([group, tabs]) => [group, tabs.filter((i) => !settings.hiddenTabs.includes(i))] as [string, number[]]).filter(([, tabs]) => tabs.length).map(([group, tabs]) => (
            <div key={group}>
              <h3>{group}</h3>
              {tabs.map((i) => (
                <button key={i} className={i === tab ? "on" : ""} aria-current={i === tab ? "page" : undefined} onClick={() => setTab(i)}>
                  <Icon name={ICONS[i]} />{TABS[i]}{i === 4 && active.length > 0 && <em>{active.length}</em>}
                </button>
              ))}
            </div>
          ))}
        </nav>
        <div className="foot">
          <button type="button" className="about" onClick={() => setAbout(true)}><Icon name="info" />About</button>
          <ThemeSwitch theme={theme} onChange={pourTo} />
        </div>
        {about && (
          <Popup onClose={() => setAbout(false)}>
            <h2 className="about-title">
              <img className="on-dark" src={logoDark} alt="Dewako" />
              <img className="on-light" src={logoLight} alt="Dewako" />
              <span>Storage Suite</span>
            </h2>
            {ident ? (
              <table className="facts">
                <tbody>
                  <tr><th>Product</th><td>{ident.product}</td></tr>
                  <tr><th>Version</th><td>{ident.version}</td></tr>
                  <tr><th>Edition</th><td>{ident.winpe ? "Recovery Environment (WinPE)" : "Windows"}</td></tr>
                  <tr><th>Logs and journals</th><td>{ident.data_dir.Ok ?? ident.data_dir.Err}</td></tr>
                </tbody>
              </table>
            ) : <small>Reading…</small>}
          </Popup>
        )}
      </aside>
      <div className="page">
        {PER_DRIVE.includes(tab) && drives.length > 0 && (
          <DriveStrip>
            {shown.map((d) => {
              const s = readings[d.id]?.smart;
              const t = s?.temperature;
              return (
                <button key={d.id} className={d === drive ? "on" : ""} onClick={() => setSelected(d.id)}>
                  <span className="name" title={d.name}>
                    <i style={s ? { background: grade(s.health.percent).fill } : undefined} /><b>{d.name}</b>
                  </span>
                  <small>{d.media} · {d.bus} · {size(d.size)}</small>
                  <span className="meter">
                    <small>Health</small>
                    <PixelBar value={s?.health.percent ?? 0} label={`Health of ${d.name}`}
                      color={s && grade(s.health.percent).fill !== "var(--lime)" ? grade(s.health.percent).fill.slice(4, -1) : undefined} />
                    <small>{s ? `${s.health.percent}%` : "—"}</small>
                  </span>
                  <span className="meter">
                    <small>Temp</small>
                    <PixelBar value={t != null ? (t / 70) * 100 : 0} label={`Temperature of ${d.name}`}
                      color={t != null && t >= 45 ? (t < 55 ? "--gold" : "--crit") : undefined} />
                    <small>{t != null ? temp(t) : "—"}</small>
                  </span>
                  {!s && (
                    <small>
                      {readings[d.id]?.skipped ? "USB: no health data yet" : "No health data"}
                      {d.status && ` · Windows: ${d.status}`}
                    </small>
                  )}
                </button>
              );
            })}
          </DriveStrip>
        )}
        <main>
          {error && <div className="card">{error}</div>}
          {drive ? (
            <>
              {(tab < 10) && (
                <header>
                  <div>
                    <h2>{TABS[tab]}</h2>
                    {PER_DRIVE.includes(tab) && (
                      <small>{[drive.name, drive.serial && `S/N ${drive.serial}`, drive.firmware && `FW ${drive.firmware}`].filter(Boolean).join(" · ")}</small>
                    )}
                  </div>
                  <div className="actions">
                    {tab < 3 && <SaveReport key={drive.id} drive={drive} reading={readings[drive.id]} />}
                    {PER_DRIVE.includes(tab) && <button onClick={refresh} disabled={busy}>{busy ? "Reading…" : "Refresh"}</button>}
                  </div>
                </header>
              )}
              {tab === 0 && <Overview drive={drive} reading={readings[drive.id]} onRead={() => readOnce(drive)} />}
              {tab === 2 && <Information key={drive.id} drive={drive} reading={readings[drive.id]} />}
              {tab === 3 && <SelfTest key={drive.id} drive={drive} reading={readings[drive.id]} onChange={refresh} />}
              {tab === 3 && <SpeedTest key={`speed${drive.id}`} drive={drive} />}
              {tab === 3 && <TestHistory reading={readings[drive.id]} />}
              {tab === 4 && <Alerts active={active} logDays={settings.alertLogDays} />}
              {tab === 13 && (
                <SettingsScreen settings={settings} tabs={[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12].filter((n) => n !== 1).map((n) => [n, TABS[n]])} onChange={saveSettings} theme={theme} onTheme={setTheme}
                  drives={everyDrive.map((d) => ({ id: d.id, name: d.name, serial: d.serial, adapter: (d as Drive & { adapter?: string }).adapter, bus: d.bus }))} options={driveOpts}
                  onOption={(key, patch) => {
                    const next = withOption(driveOpts, key, patch);
                    localStorage.setItem("driveOptions", JSON.stringify(next));
                    setDriveOpts(next);
                  }}
                  onExport={async () => {
                    const path = await save({ title: "Export settings", defaultPath: "Dewako settings.json", filters: [{ name: "JSON", extensions: ["json"] }] });
                    if (path) await invoke("save_text_file", { path, text: exportBundle(settings, driveOpts, theme) });
                    return path ? `Saved to ${path}.` : "";
                  }}
                  onImport={async () => {
                    const path = await openFile({ title: "Import settings", filters: [{ name: "JSON", extensions: ["json"] }] });
                    if (typeof path !== "string") return "";
                    const got = importBundle(await invoke<string>("read_text_file", { path }));
                    if (!got) throw new Error("That file is not a Dewako settings export.");
                    saveSettings(got.settings);
                    localStorage.setItem("driveOptions", JSON.stringify(got.drives));
                    setDriveOpts(got.drives);
                    setTheme(got.theme);
                    return "Settings imported.";
                  }}
                  onTest={() => notify("Dewako Storage Suite", "Test notification")}
                  dataFolder={ident?.data_dir.Ok ?? ""} />
              )}
              {tab === 5 && <Recovery key={drive.id} drive={drive} />}
              {tab === 6 && <CloneDrive key={drive.id} drive={drive} />}
              {tab === 7 && <HexView key={drive.id} drive={drive} />}
              {tab === 8 && <SurfaceMap key={drive.id} drive={drive} />}
              {tab === 9 && <Partitions />}
              {tab === 10 && <Backup />}
              {tab === 11 && <Archives onRestore={(p) => { setRestoreArchive(p); setTab(12); }} />}
              {tab === 12 && <Restore initialArchive={restoreArchive} />}
            </>
          ) : (
            !error && <div className="card">{busy ? "Looking for drives…" : "No drives found."}</div>
          )}
        </main>
      </div>
    </div>
  );
}
