import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { FolderField } from "./Recovery";

type Drive = { id: number; name: string; size: number };
type Progress = {
  running: boolean; done: number; total: number; bad_bytes: number; output: string; message: string;
};

const gb = (b: number) => `${(b / 1e9).toFixed(1)} GB`;

/** Offered only while the app lacks administrator rights. */
export function AdminButton() {
  const [message, setMessage] = useState("");
  const [admin, setAdmin] = useState<boolean | null>(null);
  useEffect(() => {
    invoke<boolean>("is_admin").then(setAdmin).catch(() => setAdmin(false));
  }, []);
  if (admin !== false) return null;
  return (
    <div className="row">
      <button onClick={() => invoke("restart_as_admin").catch((e) => setMessage(String(e)))}>
        Restart as administrator
      </button>
      {message && <small>{message}</small>}
    </div>
  );
}

type Surface = {
  running: boolean; source: number; full: boolean; scanned: number;
  states: number[]; speeds: number[]; message: string;
};

const CELL = [
  { name: "Not scanned", color: "var(--line)" },
  { name: "✓ Good", color: "var(--good)" },
  { name: "! Slow", color: "var(--warn)" },
  { name: "✕ Bad", color: "var(--crit)" },
];

function SpeedChart({ speeds }: { speeds: number[] }) {
  if (speeds.length < 2) return null;
  const W = 800, H = 160, top = Math.max(1, ...speeds);
  const x = (i: number) => 44 + (i * (W - 54)) / 999;
  const y = (v: number) => 10 + ((top - v) * (H - 30)) / top;
  return (
    <svg viewBox={`0 0 ${W} ${H}`}>
      {[0, top / 2, top].map((g) => (
        <g key={g}>
          <line x1="44" x2={W - 10} y1={y(g)} y2={y(g)} stroke="var(--line)" />
          <text x="0" y={y(g) + 4}>{Math.round(g)}</text>
        </g>
      ))}
      <polyline fill="none" stroke="var(--series)" strokeWidth="2"
        points={speeds.map((v, i) => `${x(i)},${y(v)}`).join(" ")} />
      <text x="44" y={H - 4}>Start of drive</text>
      <text x={W - 10} y={H - 4} textAnchor="end">End</text>
    </svg>
  );
}

export function SurfaceMap({ drive }: { drive: Drive }) {
  const [scan, setScan] = useState<Surface | null>(null);
  const [message, setMessage] = useState("");

  useEffect(() => {
    const poll = () => invoke<Surface | null>("surface_status").then(setScan).catch(console.error);
    poll();
    const timer = setInterval(poll, 1000);
    return () => clearInterval(timer);
  }, []);

  async function start(full: boolean) {
    setMessage("Starting…");
    try {
      await invoke("start_surface", { source: drive.id, full });
      setMessage("");
    } catch (e) {
      setMessage(String(e));
    }
  }
  const mine = scan?.source === drive.id ? scan : null;
  const states: number[] = mine?.states ?? Array(1000).fill(0);
  const count = (state: number) => states.filter((s) => s === state).length;

  return (
    <>
      <div className="card">
        <h2>Surface map (read-only): {drive.name}</h2>
        <small>
          Quick reads 1 MB from each of 1000 areas, so it can miss bad sectors. Full reads everything and can
          take hours on a large drive. A busy drive can show extra slow blocks.
        </small>
        <div className="row">
          <button disabled={scan?.running} onClick={() => start(false)}>Quick scan</button>
          <button disabled={scan?.running} onClick={() => start(true)}>Full scan</button>
          <button disabled={!scan?.running} onClick={() => invoke("cancel_surface")}>Cancel</button>
        </div>
        {scan?.running && !mine && <div>Another drive is being scanned.</div>}
        {message && <div>{message}</div>}
        {mine && (
          <div>
            {mine.running ? "Scanning" : mine.message} {mine.full ? "Full" : "Quick"}: {mine.scanned} of 1000 areas.
          </div>
        )}
        <div className="map">
          {states.map((s, i) => (
            <i key={i} style={{ background: CELL[s].color }}
              title={`Area ${i + 1}: ${CELL[s].name}${s ? `, ${Math.round(mine!.speeds[i])} MB/s` : ""}`} />
          ))}
        </div>
        <div className="row">
          {CELL.map((c, s) => (
            <span key={c.name}><i className="key" style={{ background: c.color }} />{c.name}: {count(s)}</span>
          ))}
        </div>
        <AdminButton />
      </div>
      {mine && mine.scanned > 1 && (
        <div className="card">
          <h2>Read speed (MB/s)</h2>
          <SpeedChart speeds={mine.speeds.slice(0, mine.scanned)} />
        </div>
      )}
    </>
  );
}

export function ImageDrive({ drive }: { drive: Drive }) {
  const [folder, setFolder] = useState("");
  const [progress, setProgress] = useState<Progress | null>(null);
  const [message, setMessage] = useState("");

  useEffect(() => {
    const poll = () => invoke<Progress | null>("image_status").then(setProgress).catch(console.error);
    poll();
    const timer = setInterval(poll, 1000);
    return () => clearInterval(timer);
  }, []);

  async function start() {
    setMessage("Checking…");
    try {
      await invoke("start_image", { source: drive.id, folder: folder.trim() });
      setMessage("");
    } catch (e) {
      setMessage(String(e));
    }
  }
  const percent = progress?.total ? (progress.done / progress.total) * 100 : 0;

  return (
    <>
      <div className="card">
        <h2>Make an image of {drive.name} ({gb(drive.size)})</h2>
        <small>
          Copies the whole drive, unused space included, into one file. The destination needs at least the
          drive's full size and must be on a different physical drive. Unreadable blocks become zeros.
        </small>
        <div className="row">
          <FolderField title="Save the image to" value={folder} onChange={setFolder} />
          <button disabled={!folder.trim() || progress?.running} onClick={start}>Create image</button>
        </div>
        {message && <div>{message}</div>}
        <AdminButton />
      </div>
      {progress && (
        <div className="card">
          <h2>{progress.running ? "Copying" : "Last image"}</h2>
          <div>{gb(progress.done)} of {gb(progress.total)} ({percent.toFixed(1)}%)</div>
          <div className="bar"><i style={{ width: `${percent}%`, background: "var(--series)" }} /></div>
          <div>Unreadable: {progress.bad_bytes.toLocaleString()} bytes</div>
          <small>{progress.output}</small>
          {progress.message && <div>{progress.message}</div>}
          {progress.running && (
            <div className="row">
              <button onClick={() => invoke("cancel_image")}>Cancel</button>
              <small>Keep the app open until it finishes.</small>
            </div>
          )}
        </div>
      )}
    </>
  );
}

const hex = (n: number, width: number) => n.toString(16).toUpperCase().padStart(width, "0");

export function HexView({ drive }: { drive: Drive }) {
  const last = Math.max(0, Math.floor(drive.size / 512) - 1);
  const [input, setInput] = useState("0");
  const [sector, setSector] = useState(0);
  const [bytes, setBytes] = useState<number[]>([]);
  const [message, setMessage] = useState("");

  async function show(n: number) {
    if (!Number.isSafeInteger(n) || n < 0 || n > last) {
      setMessage(`Enter a sector from 0 to ${last}.`);
      return;
    }
    setInput(String(n));
    try {
      setBytes(await invoke<number[]>("read_sector", { source: drive.id, sector: n }));
      setSector(n);
      setMessage("");
    } catch (e) {
      setBytes([]);
      setMessage(String(e));
    }
  }

  const rows = Array.from({ length: bytes.length / 16 }, (_, r) => {
    const row = bytes.slice(r * 16, r * 16 + 16);
    const text = row.map((b) => (b >= 32 && b < 127 ? String.fromCharCode(b) : ".")).join("");
    return `${hex(sector * 512 + r * 16, 10)}  ${row.map((b) => hex(b, 2)).join(" ")}  ${text}`;
  });

  return (
    <div className="card">
      <h2>Sector viewer (read-only): {drive.name}</h2>
      <form className="row" onSubmit={(e) => { e.preventDefault(); show(Number(input)); }}>
        <label>
          Sector (512 bytes)
          <input type="text" inputMode="numeric" value={input} onChange={(e) => setInput(e.currentTarget.value)} />
        </label>
        <button type="submit">Show</button>
        <button type="button" onClick={() => show(sector - 1)}>Previous</button>
        <button type="button" onClick={() => show(sector + 1)}>Next</button>
      </form>
      {message && <div>{message}</div>}
      {rows.length > 0 && <pre>{rows.join("\n")}</pre>}
      <AdminButton />
    </div>
  );
}
