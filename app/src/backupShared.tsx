import PixelBar from "./PixelBar";
// Shared pieces of the Backup, Archives and Restore screens: types matching the
// backup engine's commands, the job panel that shows a running job's real progress,
// and small formatting helpers.
import { useEffect, useRef, useState } from "react";
import { setBusy } from "./busy";
import { dateTime, sized } from "./units";
import { invoke } from "@tauri-apps/api/core";

export type Partition = {
  number: number; offset: number; size: number; type: string; letter: string;
  volume: string; label: string; fs: string; free: number | null; locked: boolean;
};
export type Disk = {
  number: number; id: string; model: string; size: number; style: string; sector: number;
  physical_sector?: number; system: boolean; readonly: boolean; responding: boolean;
  serial?: string; bus?: string; partitions: Partition[]; blocked?: string | null;
};
export type Job = {
  id: string; kind: string; title: string; running: boolean; finished: boolean; cancelled: boolean;
  stage: string; done: number; total: number; rate: number; elapsed_ms: number; log: string[];
  error: string | null; result: any;
};
export type PartEntry = {
  index: number; number: number; offset: number; length: number; type_id: string; kind: string;
  name: string; letter: string; label: string; fs: string; fs_size: number; support: string;
  method: string; captured: number; consistency: string; notes: string[];
};
export type VolPlan = { offset: number; letter: string; volume: string; fs: string; mode: string; consistency: string };
export type SourceDisk = {
  number: number; model: string; vendor: string; serial: string; size: number;
  logical_sector: number; physical_sector: number; style: string; table_id: string; bus: string; removable: boolean;
};
export type Performance = { chunk_size: number; workers: number; readers: number; window: number; background: boolean; on_error: string };
export type Estimate = {
  parts: PartEntry[]; volumes: VolPlan[]; bytes: number; limitations: string[]; source: SourceDisk;
  files: number; folders: number; skipped: string[]; memory: number; perf: Performance | null;
};
export type Destination = {
  folder_exists: boolean; exists: boolean; free: number | null; fs: string; disk: number | null;
  same_disk: boolean; warnings: string[]; errors: string[];
};
export type Compression = { algorithm: "none" | "lz4" | "zstd"; level: number; skip_random: boolean };
export type FileEntry = { n: number; path: string; dir: boolean; size: number; attributes: number; modified: number; created: number; skipped: string | null };
export type Manifest = {
  format: string; tool: string; created: number; kind: string; description: string; tags: string[];
  source: SourceDisk; partitions: PartEntry[]; disk_ranges: [number, number][]; method: string;
  compression: Compression; encryption: string; chunk_size: number; mode: string; files: FileEntry[];
  file_roots: string[]; limitations: string[]; plan_hash: string;
};
export type ArchiveInfo = {
  path: string; parts: [string, number][]; size: number; completeness: "complete" | "incomplete" | "missing-parts";
  missing_parts: number[]; problems: string[]; partial: boolean; version: string; archive_id: string; created: number;
  encrypted: boolean; unlocked: boolean; key_slots: string[]; chunk_size: number; split: number; public: any;
  manifest: Manifest | null; results: any; chunks: number | null; original_bytes: number | null; notes: string[];
  restore_blocked: string | null;
};
export type Bench = { name: string; mb_s: number; ratio: number | null; note: string };

export const mb = (b: number) => sized(b, () => (b >= 1e9 ? `${(b / 1e9).toFixed(2)} GB` : `${(b / 1e6).toFixed(b >= 1e7 ? 0 : 1)} MB`), 2);
export const rate = (bps: number) => `${(bps / 1e6).toFixed(bps >= 1e8 ? 0 : 1)} MB/s`;
export const secs = (ms: number) => (ms >= 60000 ? `${Math.floor(ms / 60000)} min ${Math.round((ms % 60000) / 1000)} s` : `${(ms / 1000).toFixed(1)} s`);
/** Seconds since `active` turned true (0 while it is false); ticks twice a second. */
export function useElapsed(active: boolean) {
  const [start, setStart] = useState<number | null>(null);
  const [now, setNow] = useState(Date.now());
  useEffect(() => {
    if (!active) { setStart(null); return; }
    setStart((s) => s ?? Date.now());
    const t = setInterval(() => setNow(Date.now()), 500);
    return () => clearInterval(t);
  }, [active]);
  return active && start ? Math.max(0, (now - start) / 1000) : 0;
}

/** A span for a bar's caption: "42 s", "3 min 05 s", "1 h 12 min". */
export const clock = (seconds: number) => {
  const s = Math.max(0, Math.round(seconds));
  return s >= 3600 ? `${Math.floor(s / 3600)} h ${Math.floor((s % 3600) / 60)} min`
    : s >= 60 ? `${Math.floor(s / 60)} min ${String(s % 60).padStart(2, "0")} s` : `${s} s`;
};
export const when = (unix: number) => (unix ? dateTime(unix * 1000) : "unknown");
export const errText = (e: unknown) => (typeof e === "string" ? e : e instanceof Error ? e.message : JSON.stringify(e));

export function diskName(d: Pick<Disk, "number" | "model" | "size">) {
  return `Disk ${d.number}: ${d.model || "unknown model"} (${mb(d.size)})`;
}

export function Popup({ onClose, children, close = "Close", wide = false }: { onClose: () => void; children: React.ReactNode; close?: string; wide?: boolean }) {
  const ref = useRef<HTMLDialogElement>(null);
  const closeRef = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    if (!ref.current?.open) ref.current?.showModal();
    // Enter alone must never be the answer that erases something.
    if (close === "Cancel") closeRef.current?.focus();
  }, []);
  return (
    <dialog ref={ref} className={wide ? "popup wide" : "popup"} onClose={onClose}>
      {children}
      <button type="button" ref={closeRef} onClick={onClose}>{close}</button>
    </dialog>
  );
}

/** The warning before something is erased. Only its red button goes on; Cancel has the focus. */
export function Warning({ title, children, proceed, onProceed, onCancel }: {
  title: string; children: React.ReactNode; proceed: string; onProceed: () => void; onCancel: () => void;
}) {
  return (
    <Popup onClose={onCancel} close="Cancel">
      <h2>⚠ {title}</h2>
      {children}
      <button type="button" className="danger" onClick={onProceed}>{proceed}</button>
    </Popup>
  );
}

/** Polls the running job. Progress, rate and elapsed time come from the engine's real counts. */
export function useJob(onEnd?: (j: Job) => void) {
  const [job, setJob] = useState<Job | null>(null);
  const ended = useRef<string>("");
  const endRef = useRef(onEnd);
  endRef.current = onEnd;
  useEffect(() => {
    let live = true;
    const tick = async () => {
      try {
        const j = await invoke<Job | null>("backup_job");
        if (!live) return;
        setJob(j);
        if (j && !j.running && ended.current !== j.id) {
          ended.current = j.id;
          endRef.current?.(j);
        }
      } catch { /* the next tick tries again */ }
    };
    tick();
    const t = setInterval(tick, 500);
    return () => { live = false; clearInterval(t); };
  }, []);
  return job;
}

/** A running or finished job: stage, a bar from real byte counts, the log, Cancel. */
export function JobPanel({ job, kinds }: { job: Job | null; kinds: string[] }) {
  const mine = !!job && kinds.includes(job.kind) && job.running;
  useEffect(() => {
    setBusy(`job:${kinds.join(",")}`, mine);
    return () => setBusy(`job:${kinds.join(",")}`, false);
  }, [mine]);
  if (!job || !kinds.includes(job.kind)) return null;
  const pct = job.total > 0 ? Math.min(100, (job.done / job.total) * 100) : null;
  return (
    <div className={`card job ${job.error ? "failed" : job.finished ? "ok" : ""}`}>
      <div className="row spread">
        <b>{job.title}</b>
        {job.running
          ? <button onClick={() => invoke("backup_job_cancel")}>Cancel</button>
          : <span className={job.error ? "badge danger" : "badge"}>{job.error ? (job.cancelled ? "Cancelled" : "Failed") : "Finished"}</span>}
      </div>
      <div>{job.stage}{job.running && pct !== null && ` — ${pct.toFixed(1)}%`}</div>
      {(job.running || (job.finished && !job.error)) && (
        <PixelBar task live={job.running} value={job.running ? pct : 100} label={job.title} />
      )}
      <small>
        {job.total > 0 && `${mb(job.done)} of ${mb(job.total)}`}
        {job.rate > 0 && ` · ${rate(job.rate)}`}
        {job.running && job.elapsed_ms > 0 && ` · ${clock(job.elapsed_ms / 1000)} so far`}
        {job.running && job.rate > 0 && job.total > job.done && ` · about ${clock((job.total - job.done) / job.rate)} left in this step`}
        {!job.running && job.elapsed_ms > 0 && ` · took ${secs(job.elapsed_ms)}`}
      </small>
      {job.error && <p className="sev-error">{job.error}</p>}
      <details>
        <summary>Log ({job.log.length})</summary>
        <ol className="job-log">{job.log.map((l, i) => <li key={i}>{l}</li>)}</ol>
      </details>
    </div>
  );
}

export function Issues({ errors = [], warnings = [], notes = [] }: { errors?: string[]; warnings?: string[]; notes?: string[] }) {
  if (!errors.length && !warnings.length && !notes.length) return null;
  return (
    <ul className="issues">
      {errors.map((e) => <li key={"e" + e} className="sev-error">✖ {e}</li>)}
      {warnings.map((w) => <li key={"w" + w} className="sev-warning">⚠ {w}</li>)}
      {notes.map((n) => <li key={"n" + n} className="sev-info">ℹ {n}</li>)}
    </ul>
  );
}

/** The verification result of a finished backup or restore, naming the exact level reached. */
export function Verification({ v }: { v: any }) {
  if (!v) return null;
  const rows: [string, string][] = [];
  for (const k of ["structure", "chunks", "readback"]) if (typeof v[k] === "string") rows.push([k, v[k]]);
  // A restore's verification (restore::Verification).
  if (typeof v.data_checked === "number") {
    rows.push(["data", `${v.data_checked} chunk(s) read back and compared${v.data_mismatches?.length ? `; ${v.data_mismatches.length} DIFFERED` : ", all matched"}${v.data_skipped ? `; ${v.data_skipped} changed on purpose (table or boot sector), checked through the table and file systems` : ""}`]);
  }
  if (typeof v.table === "string") rows.push(["partition table", `${v.table_ok ? "✔" : "✖"} ${v.table}`]);
  if (Array.isArray(v.filesystems)) for (const [n, fs, ok, why] of v.filesystems) rows.push([`partition ${n}`, `${ok ? "✔" : "✖"} ${fs}: ${why}`]);
  if (typeof v.level === "string") rows.push(["level reached", v.level]);
  if (!rows.length) rows.push(["result", JSON.stringify(v)]);
  return (
    <table className="plan-table">
      <tbody>{rows.map(([k, t], i) => <tr key={i}><th>{k}</th><td>{t}</td></tr>)}</tbody>
    </table>
  );
}
