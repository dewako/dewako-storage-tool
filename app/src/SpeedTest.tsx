import PixelBar from "./PixelBar";
import { useEffect, useRef, useState } from "react";
import { currentSettings } from "./settings";
import { dateTime } from "./units";
import { clock, useElapsed } from "./backupShared";
import { invoke } from "@tauri-apps/api/core";
import { save } from "@tauri-apps/plugin-dialog";
import { angleFor, arc, iops, latency, polar, scaleFor, speed, START, SWEEP, ticks } from "./speedMath";

type Volume = { letter: string; label: string; fs: string; size: number; free: number };
type Drive = { id: number; name: string; media: string; bus: string; size: number; serial: string; firmware: string; volumes: Volume[] };

type Result = {
  name: string; write: boolean; random: boolean; block: number; depth: number;
  mb_s: number; iops: number; bytes: number; seconds: number;
  mean_us: number; p50_us: number; p99_us: number; p999_us: number; max_us: number;
  cpu: number; samples: number[]; error: string | null;
};
type Progress = {
  running: boolean; drive: number; target: string; phase: string; test: number; tests: number;
  write: boolean; mb_s: number; iops: number; samples: number[]; results: Result[];
  profile: [number, number][]; message: string;
};

const RAW = "raw";
const SIZES = [256, 1024, 4096];
const SECONDS = [3, 5, 10];

/** A speedometer dial: scale grows with the fastest speed seen, needle eases to the value. */
export function Speedometer({ value, top, unit = "MB/s", sub, write }: {
  value: number; top: number; unit?: string; sub?: string; write?: boolean;
}) {
  const max = scaleFor(Math.max(value, top));
  const size = 260;
  const c = size / 2, r = size * 0.4;
  const end = START + SWEEP;
  const needle = angleFor(value, max);
  const color = write ? "var(--speed-write)" : "var(--speed-read)";
  return (
    <svg className="speedo" viewBox={`0 0 ${size} ${size * 0.86}`} role="img"
      aria-label={`${speed(value)} ${unit}${sub ? `, ${sub}` : ""}`}>
      <path d={arc(c, c, r, START, end)} className="track" style={{ strokeWidth: size * 0.06 }} />
      {value > 0 && <path d={arc(c, c, r, START, Math.max(START + 0.5, needle))} className="fill"
        style={{ stroke: color, strokeWidth: size * 0.06 }} />}
      {Array.from({ length: 21 }, (_, i) => {
        const deg = START + (SWEEP * i) / 20;
        const major = i % 5 === 0;
        const [x1, y1] = polar(c, c, r - size * (major ? 0.075 : 0.05), deg);
        const [x2, y2] = polar(c, c, r - size * 0.035, deg);
        return <line key={i} x1={x1} y1={y1} x2={x2} y2={y2} className={major ? "tick major" : "tick"} />;
      })}
      {ticks(max).map((t, i) => {
        const [x, y] = polar(c, c, r - size * 0.14, START + (SWEEP * i) / 4);
        return <text key={i} x={x} y={y + 4} className="label" textAnchor="middle">{t.label}</text>;
      })}
      <g className="needle" style={{ transform: `rotate(${needle}deg)`, transformOrigin: `${c}px ${c}px` }}>
        <line x1={c - r * 0.12} y1={c} x2={c + r * 0.86} y2={c} style={{ stroke: color }} />
      </g>
      <circle cx={c} cy={c} r={size * 0.035} className="hub" style={{ fill: color }} />
      <text x={c} y={c + size * 0.2} className="reading" textAnchor="middle" style={{ fontSize: size * 0.12 }}>
        {speed(value)}
      </text>
      <text x={c} y={c + size * 0.28} className="unit" textAnchor="middle" style={{ fontSize: size * 0.06 }}>
        {sub ? `${unit} · ${sub}` : unit}
      </text>
    </svg>
  );
}

/** Speed over time for the running or a finished test. */
function Trace({ samples, write, height = 70 }: { samples: number[]; write?: boolean; height?: number }) {
  if (samples.length < 2) return <svg className="trace" viewBox={`0 0 300 ${height}`} />;
  const top = Math.max(...samples) * 1.1 || 1;
  const x = (i: number) => (i * 300) / (samples.length - 1);
  const y = (v: number) => height - 2 - (v / top) * (height - 6);
  const line = samples.map((v, i) => `${x(i).toFixed(1)},${y(v).toFixed(1)}`).join(" ");
  const color = write ? "var(--speed-write)" : "var(--speed-read)";
  return (
    <svg className="trace" viewBox={`0 0 300 ${height}`} preserveAspectRatio="none">
      <polygon points={`0,${height} ${line} 300,${height}`} style={{ fill: color, opacity: 0.15 }} />
      <polyline points={line} style={{ stroke: color }} />
    </svg>
  );
}

function Profile({ points }: { points: [number, number][] }) {
  if (points.length < 2) return <small>The graph fills in as the drive is read.</small>;
  const W = 800, H = 200, top = Math.max(...points.map((p) => p[1])) * 1.1 || 1;
  const x = (pct: number) => 44 + (pct * (W - 54)) / 100;
  const y = (v: number) => 10 + (H - 40) * (1 - v / top);
  return (
    <svg viewBox={`0 0 ${W} ${H}`} className="profile">
      {[0, 0.5, 1].map((f) => (
        <g key={f}>
          <line x1="44" x2={W - 10} y1={y(top * f)} y2={y(top * f)} stroke="var(--line)" />
          <text x="0" y={y(top * f) + 4}>{speed(top * f)}</text>
        </g>
      ))}
      <polyline fill="none" stroke="var(--speed-read)" strokeWidth="2"
        points={points.map((p) => `${x(p[0])},${y(p[1])}`).join(" ")} />
      {points.map((p, i) => (
        <circle key={i} cx={x(p[0])} cy={y(p[1])} r="5" fill="transparent">
          <title>{`${p[0].toFixed(1)}% into the drive: ${speed(p[1])} MB/s`}</title>
        </circle>
      ))}
      <text x="44" y={H - 6}>Start of drive</text>
      <text x={W - 10} y={H - 6} textAnchor="end">End</text>
    </svg>
  );
}

const same = (a: Result, b: Result) => a.random === b.random && a.block === b.block && a.depth === b.depth;
const label = (r: Result) => `${r.random ? "Random" : "Sequential"} ${r.block >= 1048576 ? `${r.block / 1048576} MB` : `${r.block / 1024} KB`}, Q${r.depth}`;

/** The last finished test of a drive, kept so its results show until the next test. */
type Saved = { when: number; target: string; seconds: number; results: Result[]; profile: [number, number][] };
const savedKey = (d: Drive) => `speed:${d.serial || d.name}`;
function loadSaved(d: Drive): Saved | null {
  try {
    const s = JSON.parse(localStorage.getItem(savedKey(d)) ?? "null");
    return s && Array.isArray(s.results) && s.results.length ? s : null;
  } catch {
    return null;
  }
}

function asText(s: Saved, drive: Drive): string {
  const lines = [`Speed test: ${drive.name} (${s.target}), ${dateTime(s.when)}`, ""];
  for (const r of s.results) {
    lines.push(`${r.name}: ${speed(r.mb_s)} MB/s, ${iops(r.iops)} IOPS, latency mean ${latency(r.mean_us)}, ` +
      `p50 ${latency(r.p50_us)}, p99 ${latency(r.p99_us)}, p99.9 ${latency(r.p999_us)}, max ${latency(r.max_us)}, CPU ${r.cpu.toFixed(1)}%` +
      (r.error ? `, error: ${r.error}` : ""));
  }
  if (s.profile.length) {
    const v = s.profile.map((q) => q[1]);
    lines.push("", `Read across the drive: ${speed(Math.min(...v))} to ${speed(Math.max(...v))} MB/s over ${v.length} points`);
  }
  return lines.join("\n");
}

export default function SpeedTest({ drive }: { drive: Drive }) {
  const lettered = drive.volumes.filter((v) => v.letter);
  const [target, setTarget] = useState(() => [...lettered].sort((a, b) => b.free - a.free)[0]?.letter ?? RAW);
  const [sizeMb, setSizeMb] = useState(1024);
  const [seconds, setSeconds] = useState(() => currentSettings().speedSeconds);
  const [writes, setWrites] = useState(() => currentSettings().speedWrites);
  const [profile, setProfile] = useState(() => currentSettings().speedAcross);
  const [progress, setProgress] = useState<Progress | null>(null);
  const [saved, setSaved] = useState<Saved | null>(() => loadSaved(drive));
  const [pick, setPick] = useState<Result | null>(null);
  const [error, setError] = useState("");
  const [note, setNote] = useState("");
  const top = useRef(0);
  const startedWith = useRef(seconds);

  // Poll while a test runs, and once on opening to pick up a test started earlier.
  useEffect(() => {
    let stop = false;
    let timer = 0;
    async function poll() {
      try {
        const p = await invoke<Progress | null>("speed_test_status");
        if (stop) return;
        setProgress(p && p.drive === drive.id ? p : p?.running ? p : null);
        if (p?.running) timer = window.setTimeout(poll, 200);
      } catch (e) {
        setError(String(e));
      }
    }
    poll();
    return () => {
      stop = true;
      clearTimeout(timer);
    };
  }, [drive.id, progress?.running]);

  // A finished test of this drive becomes its saved result. The same results seen again
  // (coming back to the tab) keep their original time.
  useEffect(() => {
    if (!progress || progress.running || progress.drive !== drive.id || !progress.results.length) return;
    const old = loadSaved(drive);
    if (old && JSON.stringify(old.results) === JSON.stringify(progress.results)) return;
    const next: Saved = { when: Date.now(), target: progress.target, seconds: startedWith.current, results: progress.results, profile: progress.profile };
    localStorage.setItem(savedKey(drive), JSON.stringify(next));
    setSaved(next);
    setPick(null);
  }, [progress, drive]);

  const running = !!progress?.running;
  const elsewhere = running && progress?.drive !== drive.id;
  const file = target !== RAW;
  const chosen = lettered.find((v) => v.letter === target);
  const live = progress && running && !elsewhere ? progress : null;
  const testSeconds = useElapsed(!!live);
  // While a test runs: its results so far. Otherwise: the last finished test, kept.
  const shown: Saved | null = live
    ? { when: Date.now(), target: live.target, seconds: startedWith.current, results: live.results, profile: live.profile }
    : saved;
  const results = shown?.results ?? [];
  top.current = Math.max(live ? top.current : 0, live?.mb_s ?? 0, ...results.map((r) => r.mb_s));
  // The dial: the live speed, or the picked result (the first one unless one is clicked).
  const onDial = live ? null : (pick && results.find((r) => same(r, pick) && r.write === pick.write)) ?? results[0] ?? null;

  async function start() {
    setError("");
    setNote("");
    setPick(null);
    top.current = 0;
    startedWith.current = seconds;
    try {
      await invoke("start_speed_test", {
        options: { drive: drive.id, letter: file ? target : null, size_mb: sizeMb, seconds, writes: file && writes, profile },
      });
      setProgress({
        running: true, drive: drive.id, target: "", phase: "Starting", test: 0, tests: 0, write: false,
        mb_s: 0, iops: 0, samples: [], results: [], profile: [], message: "",
      });
    } catch (e) {
      setError(String(e));
    }
  }

  async function savePdf() {
    if (!saved) return;
    setNote("");
    try {
      const when = new Date(saved.when);
      const day = when.toISOString().slice(0, 10);
      const path = await save({
        title: "Save speed test report",
        defaultPath: `${drive.name.replace(/[^\w-]+/g, "_")}_speed_${day}.pdf`,
        filters: [{ name: "PDF", extensions: ["pdf"] }],
      });
      if (!path) return;
      const size = drive.size >= 1e12 ? `${(drive.size / 1e12).toFixed(1)} TB` : `${Math.round(drive.size / 1e9)} GB`;
      await invoke("save_speed_pdf", {
        path,
        report: {
          drive: `${drive.name} (disk ${drive.id})`,
          details: [
            ["Tested", dateTime(when.getTime())], ["Target", saved.target],
            ["Drive", `${drive.media} · ${drive.bus} · ${size}`], ["Serial", drive.serial || "—"],
            ["Each test", `${saved.seconds} seconds`], ["Firmware", drive.firmware || "—"],
          ],
          results: saved.results,
          profile: saved.profile,
        },
      });
      setNote(`Saved to ${path}`);
    } catch (e) {
      setNote(String(e));
    }
  }

  // One row per kind of test, its read and write side by side. Click one to show it on the dial.
  const kinds = results.filter((r, i) => results.findIndex((q) => same(q, r)) === i);
  const side = (kind: Result, write: boolean) => results.find((r) => same(r, kind) && r.write === write);
  const cells = (r: Result | undefined) => {
    if (!r) return [<td key="n" colSpan={4} className="none">—</td>];
    if (r.error && !r.bytes) return [<td key="e" colSpan={4} className="speed-error" title={r.error}>✕ failed</td>];
    const picked = !!onDial && same(onDial, r) && onDial.write === r.write;
    const props = {
      className: `${picked ? "picked " : ""}${r.write ? "w" : "r"}`,
      onClick: () => !live && setPick(r),
      title: live ? undefined : "Show on the speedometer",
    };
    return [
      <td key="m" {...props} className={`big ${props.className}`}>{speed(r.mb_s)}{r.error && " ✕"}</td>,
      <td key="i" {...props}>{iops(r.iops)}</td>,
      <td key="l" {...props} title={`p50 ${latency(r.p50_us)}, p99.9 ${latency(r.p999_us)}, max ${latency(r.max_us)}, CPU ${r.cpu.toFixed(1)}%`}>{latency(r.mean_us)}</td>,
      <td key="p" {...props}>{latency(r.p99_us)}</td>,
    ];
  };

  return (
    <>
      <div className="card speedtest">
        <h2>Speed test</h2>
        <small>
          Reads and writes with several requests in flight, bypassing Windows' cache.
          Write tests use a temporary hidden file on the chosen volume, which Windows deletes when the test ends,
          even if the app closes. The raw disk is only ever read.
        </small>
        <div className="row">
          <label>
            Test on
            <select value={target} disabled={running} onChange={(e) => setTarget(e.currentTarget.value)}>
              {lettered.map((v) => (
                <option key={v.letter} value={v.letter}>
                  Test file on {v.letter.replace(/:$/, "")}: {v.label && `${v.label} `}({Math.round(v.free / 1e9)} GB free)
                </option>
              ))}
              <option value={RAW}>Raw disk, read-only (administrator)</option>
            </select>
          </label>
          {file && (
            <label>
              File size
              <select value={sizeMb} disabled={running} onChange={(e) => setSizeMb(+e.currentTarget.value)}>
                {SIZES.map((s) => <option key={s} value={s}>{s >= 1024 ? `${s / 1024} GB` : `${s} MB`}</option>)}
              </select>
            </label>
          )}
          <label>
            Each test
            <select value={seconds} disabled={running} onChange={(e) => setSeconds(+e.currentTarget.value)}>
              {SECONDS.map((s) => <option key={s} value={s}>{s} seconds</option>)}
            </select>
          </label>
          {file && (
            <label>
              Write tests
              <input type="checkbox" checked={writes} disabled={running} onChange={(e) => setWrites(e.currentTarget.checked)} />
            </label>
          )}
          <label title="Reads 32 MB at 64 places from the start to the end of the drive. Read-only; needs administrator rights.">
            Read across the drive
            <input type="checkbox" checked={profile} disabled={running} onChange={(e) => setProfile(e.currentTarget.checked)} />
          </label>
        </div>
        <div className="row">
          {running
            ? <button onClick={() => invoke("stop_speed_test")} disabled={elsewhere}>Stop</button>
            : <button className="primary" onClick={start}
              disabled={file && !!chosen && chosen.free < sizeMb * 1048576 + 536870912}>Start</button>}
          {!live && saved && (
            <>
              <button onClick={savePdf}>Save PDF report…</button>
              <button onClick={() => navigator.clipboard.writeText(asText(saved, drive))
                .then(() => setNote("Copied.")).catch((e) => setNote(String(e)))}>Copy results</button>
            </>
          )}
          {note && <small>{note}</small>}
        </div>
        {file && chosen && chosen.free < sizeMb * 1048576 + 536870912 && (
          <small>{target}: has too little free space for a {sizeMb} MB test file plus 512 MB to spare.</small>
        )}
        {elsewhere && <small>A speed test is running on another drive.</small>}
        {error && <small className="speed-error">{error}</small>}

        <div className="speed-live">
          <div className="speed-dial">
            <Speedometer
              value={live ? live.mb_s : onDial?.mb_s ?? 0}
              top={top.current}
              sub={live ? `${iops(live.iops)} IOPS` : onDial ? `${iops(onDial.iops)} IOPS` : undefined}
              write={live ? live.write : onDial?.write} />
            <small className="speed-caption">
              {live ? live.phase : onDial ? `${label(onDial)} ${onDial.write ? "write" : "read"}` : "Not tested yet"}
            </small>
          </div>
          <div className="speed-status">
            {live ? (
              <>
                <b>{live.phase}</b>
                {live.tests > 0 && <small>Step {Math.min(live.test + 1, live.tests)} of {live.tests} · {live.target} · {clock(testSeconds)} so far</small>}
                <PixelBar task live value={live.tests > 0 ? (100 * live.test) / live.tests : null} label="Speed test" />
                <Trace samples={live.samples} write={live.write} />
              </>
            ) : saved ? (
              <>
                <b>{progress && !progress.running && progress.drive === drive.id && progress.message !== "Finished." ? progress.message : "Last test"}</b>
                <small>{dateTime(saved.when)} · {saved.target} · {saved.seconds} s per test</small>
              </>
            ) : (
              <>
                <b>{progress?.message || "No results yet"}</b>
                <small>Press Start to measure this drive. Results stay here until the next test.</small>
              </>
            )}
            {kinds.length > 0 && (
              <table className="speed-table">
                <thead>
                  <tr><th /><th colSpan={4} className="read">Read</th><th colSpan={4} className="write">Write</th></tr>
                  <tr><th>Test</th>
                    <th>MB/s</th><th>IOPS</th><th>Latency</th><th>p99</th>
                    <th>MB/s</th><th>IOPS</th><th>Latency</th><th>p99</th></tr>
                </thead>
                <tbody>
                  {kinds.map((k) => (
                    <tr key={label(k)}>
                      <th>{label(k)}</th>
                      {cells(side(k, false))}
                      {cells(side(k, true))}
                    </tr>
                  ))}
                </tbody>
              </table>
            )}
            {kinds.length > 0 && !live && (
              <small>Click a result to show it on the speedometer. Point at a latency for p50, p99.9, maximum and CPU.</small>
            )}
          </div>
        </div>
      </div>

      {(shown?.profile.length ?? 0) > 0 || (live && profile) ? (
        <div className="card">
          <h2>Read speed across the drive</h2>
          <Profile points={shown?.profile ?? []} />
        </div>
      ) : null}
    </>
  );
}
