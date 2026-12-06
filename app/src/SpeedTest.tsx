import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { angleFor, arc, digits, iops, latency, polar, scaleFor, speed, START, SWEEP, ticks } from "./speedMath";

type Volume = { letter: string; label: string; fs: string; size: number; free: number };
type Drive = { id: number; name: string; bus: string; size: number; volumes: Volume[] };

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
type Look = "speedometer" | "digital";

const RAW = "raw";
const SIZES = [256, 1024, 4096];
const SECONDS = [3, 5, 10];

/** A speedometer dial: scale grows with the fastest speed seen, needle eases to the value. */
export function Speedometer({ value, top, unit = "MB/s", sub, write, small }: {
  value: number; top: number; unit?: string; sub?: string; write?: boolean; small?: boolean;
}) {
  const max = scaleFor(Math.max(value, top));
  const size = small ? 150 : 260;
  const c = size / 2, r = size * 0.4;
  const end = START + SWEEP;
  const needle = angleFor(value, max);
  const color = write ? "var(--speed-write)" : "var(--speed-read)";
  return (
    <svg className={`speedo${small ? " small" : ""}`} viewBox={`0 0 ${size} ${size * 0.86}`} role="img"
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
      {!small && ticks(max).map((t, i) => {
        const [x, y] = polar(c, c, r - size * 0.14, START + (SWEEP * i) / 4);
        return <text key={i} x={x} y={y + 4} className="label" textAnchor="middle">{t.label}</text>;
      })}
      <g className="needle" style={{ transform: `rotate(${needle}deg)`, transformOrigin: `${c}px ${c}px` }}>
        <line x1={c - r * 0.12} y1={c} x2={c + r * 0.86} y2={c} style={{ stroke: color }} />
      </g>
      <circle cx={c} cy={c} r={size * 0.035} className="hub" style={{ fill: color }} />
      <text x={c} y={c + size * 0.2} className="reading" textAnchor="middle" style={{ fontSize: size * (small ? 0.15 : 0.12) }}>
        {speed(value)}
      </text>
      <text x={c} y={c + size * (small ? 0.31 : 0.28)} className="unit" textAnchor="middle" style={{ fontSize: size * (small ? 0.075 : 0.05) }}>
        {sub ? `${unit} · ${sub}` : unit}
      </text>
    </svg>
  );
}

/** A seven-segment style readout, with the unlit "8"s showing behind like a real display. */
export function Digital({ value, sub, write, label, small }: {
  value: number; sub?: string; write?: boolean; label?: string; small?: boolean;
}) {
  const text = digits(speed(value), 6);
  return (
    <div className={`lcd${small ? " small" : ""}${write ? " write" : ""}`} role="img" aria-label={`${speed(value)} MB/s${sub ? `, ${sub}` : ""}`}>
      {label && <div className="lcd-label">{label}</div>}
      <div className="lcd-digits">
        <span className="ghost" aria-hidden="true">{text.replace(/[0-9 ]/g, "8")}</span>
        <span className="lit">{text}</span>
        <span className="lcd-unit">MB/s</span>
      </div>
      {sub && <div className="lcd-sub">{sub}</div>}
    </div>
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

function asText(p: Progress, drive: Drive): string {
  const lines = [`Speed test: ${drive.name} (${p.target})`, ""];
  for (const r of p.results) {
    lines.push(`${r.name}: ${speed(r.mb_s)} MB/s, ${iops(r.iops)} IOPS, latency mean ${latency(r.mean_us)}, ` +
      `p50 ${latency(r.p50_us)}, p99 ${latency(r.p99_us)}, p99.9 ${latency(r.p999_us)}, max ${latency(r.max_us)}, CPU ${r.cpu.toFixed(1)}%` +
      (r.error ? `, error: ${r.error}` : ""));
  }
  if (p.profile.length) {
    const v = p.profile.map((q) => q[1]);
    lines.push("", `Read across the drive: ${speed(Math.min(...v))} to ${speed(Math.max(...v))} MB/s over ${v.length} points`);
  }
  return lines.join("\n");
}

export default function SpeedTest({ drive }: { drive: Drive }) {
  const lettered = drive.volumes.filter((v) => v.letter);
  const [target, setTarget] = useState(() => lettered.sort((a, b) => b.free - a.free)[0]?.letter ?? RAW);
  const [sizeMb, setSizeMb] = useState(1024);
  const [seconds, setSeconds] = useState(5);
  const [writes, setWrites] = useState(true);
  const [profile, setProfile] = useState(false);
  const [look, setLook] = useState<Look>(() => (localStorage.getItem("speedLook") as Look) || "speedometer");
  const [progress, setProgress] = useState<Progress | null>(null);
  const [error, setError] = useState("");
  const [copied, setCopied] = useState("");
  const top = useRef(0);

  useEffect(() => localStorage.setItem("speedLook", look), [look]);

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

  const running = !!progress?.running;
  const elsewhere = running && progress?.drive !== drive.id;
  const file = target !== RAW;
  const chosen = lettered.find((v) => v.letter === target);
  if (progress) top.current = Math.max(top.current, progress.mb_s, ...progress.results.map((r) => r.mb_s));

  async function start() {
    setError("");
    setCopied("");
    top.current = 0;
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

  const reads = progress?.results.filter((r) => !r.write) ?? [];
  const writesDone = progress?.results.filter((r) => r.write) ?? [];
  const live = progress && running ? progress : null;
  const sub = live ? `${iops(live.iops)} IOPS` : undefined;

  const resultTile = (r: Result) => (
    <div key={r.name} className={`speed-result${r.write ? " write" : ""}`}>
      <small className="speed-name">{r.name}</small>
      {look === "speedometer"
        ? <Speedometer value={r.mb_s} top={top.current} sub={`${iops(r.iops)} IOPS`} write={r.write} small />
        : <Digital value={r.mb_s} sub={`${iops(r.iops)} IOPS`} write={r.write} small />}
      <Trace samples={r.samples} write={r.write} height={36} />
      <table className="speed-detail"><tbody>
        <tr><th>Latency mean</th><td>{latency(r.mean_us)}</td><th>p50</th><td>{latency(r.p50_us)}</td></tr>
        <tr><th>p99</th><td>{latency(r.p99_us)}</td><th>p99.9</th><td>{latency(r.p999_us)}</td></tr>
        <tr><th>Max</th><td>{latency(r.max_us)}</td><th>CPU</th><td>{r.cpu.toFixed(1)}%</td></tr>
      </tbody></table>
      {r.error && <small className="speed-error">✕ {r.error}</small>}
    </div>
  );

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
                  Test file on {v.letter}: {v.label && `${v.label} `}({Math.round(v.free / 1e9)} GB free)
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
          <div className="segmented" role="radiogroup" aria-label="Display">
            <button role="radio" aria-checked={look === "speedometer"} className={look === "speedometer" ? "on" : ""}
              onClick={() => setLook("speedometer")}>⏲ Speedometer</button>
            <button role="radio" aria-checked={look === "digital"} className={look === "digital" ? "on" : ""}
              onClick={() => setLook("digital")}>🔢 Digital</button>
          </div>
          {running
            ? <button onClick={() => invoke("stop_speed_test")} disabled={elsewhere}>Stop</button>
            : <button className="primary" onClick={start}
              disabled={file && !!chosen && chosen.free < sizeMb * 1048576 + 536870912}>Start</button>}
          {progress && !running && progress.results.length > 0 && (
            <button onClick={() => navigator.clipboard.writeText(asText(progress, drive))
              .then(() => setCopied("Copied.")).catch((e) => setCopied(String(e)))}>Copy results</button>
          )}
          {copied && <small>{copied}</small>}
        </div>
        {file && chosen && chosen.free < sizeMb * 1048576 + 536870912 && (
          <small>{target}: has too little free space for a {sizeMb} MB test file plus 512 MB to spare.</small>
        )}
        {elsewhere && <small>A speed test is running on another drive.</small>}
        {error && <small className="speed-error">{error}</small>}

        {(live || progress?.results.length) ? (
          <div className="speed-live">
            {look === "speedometer"
              ? <Speedometer value={live?.mb_s ?? 0} top={top.current} sub={sub} write={live?.write} />
              : <Digital value={live?.mb_s ?? 0} sub={sub} write={live?.write} label={live ? (live.write ? "WRITE" : "READ") : "IDLE"} />}
            <div className="speed-status">
              <b>{live ? live.phase : progress?.message}</b>
              {live && live.tests > 0 && <small>Step {Math.min(live.test + 1, live.tests)} of {live.tests} · {live.target}</small>}
              {!live && progress?.target && <small>{progress.target}</small>}
              {live && <div className="bar"><i style={{ width: `${(100 * live.test) / Math.max(1, live.tests)}%`, background: "var(--series)" }} /></div>}
              <Trace samples={live?.samples ?? []} write={live?.write} />
            </div>
          </div>
        ) : null}
      </div>

      {reads.length > 0 && (
        <div className="card">
          <h2>Read</h2>
          <div className="speed-grid">{reads.map(resultTile)}</div>
        </div>
      )}
      {writesDone.length > 0 && (
        <div className="card">
          <h2>Write</h2>
          <div className="speed-grid">{writesDone.map(resultTile)}</div>
        </div>
      )}
      {(profile || (progress?.profile.length ?? 0) > 0) && progress && (progress.profile.length > 0 || running) && (
        <div className="card">
          <h2>Read speed across the drive</h2>
          <Profile points={progress.profile} />
        </div>
      )}
    </>
  );
}
