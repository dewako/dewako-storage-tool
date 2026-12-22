import PixelBar from "./PixelBar";
import { Fragment, useCallback, useEffect, useRef, useState } from "react";
import { clock, useElapsed } from "./backupShared";
import { invoke } from "@tauri-apps/api/core";
import { useSafetyGate } from "./SafetyGate";
import { MIB, firstFit, gaps, mb, size, swap, type Span } from "./planMath";

// ---- Shapes the backend sends (src-tauri/src/storage). ----

export type Issue = { severity: "info" | "warning" | "error"; code: string; message: string };
export type VPart = {
  key: string; number: number; offset: number; length: number; kind: string; ordinary: boolean; fs: string;
  label: string; letter: string; locked: boolean; encrypted: boolean; logical: boolean; fs_ok: boolean;
  min_length: number | null; bins: number[]; bin_bytes: number; planned: boolean;
};
export type VDisk = {
  number: number; id: string; windows_id: string; model: string; style: string; sector: number; size: number;
  usable: [number, number]; capacity: number; system: boolean; readonly: boolean; table_ok: boolean;
  parts: VPart[]; reserved: [number, number][]; used_letters: string[];
};
export type Op =
  | { op: "create"; key: string; offset: number; length: number; fs: string; label: string }
  | { op: "delete"; key: string }
  | { op: "format"; key: string; fs: string; label: string }
  | { op: "resize"; key: string; length: number }
  | { op: "move"; key: string; offset: number }
  | { op: "label"; key: string; label: string }
  | { op: "letter"; key: string; letter: string }
  | { op: "unletter"; key: string };
type Step = {
  summary: string; target: string; destructive: boolean; protected: boolean; reboot: boolean;
  mode: "online" | "offline"; consequences: string[]; moves: number; issues: Issue[];
};
type Plan = { valid: boolean; steps: Step[]; layouts: VDisk[]; issues: Issue[]; protected: boolean; reboot: boolean };
type Support = { capability: string; level: "supported" | "unsupported"; how: string; online: boolean };
type FsInfo = {
  kind: string; serial: string; cluster: number; clusters: number; size: number; encrypted: boolean; issues: Issue[];
  allocation: { used: number; bins: number[]; bin_clusters: number; source: string; fixed: { name: string; first: number; count: number }[] } | null;
  min_size: number | null; allocation_ms: number;
};
type PartAnalysis = {
  entry: { offset: number; length: number; kind: string; name: string; logical: boolean };
  number: number; letter: string; label: string; windows_fs: string; locked: boolean; fs: FsInfo; capabilities: Support[];
};
type Analysis = {
  disk: number; model: string;
  table: { style: string; issues: Issue[]; backup_ok: boolean; capacity: number; entries: unknown[] };
  partitions: PartAnalysis[];
  timings: { discovery_ms: number; table_ms: number; filesystems_ms: number; allocation_ms: number; total_ms: number };
  vdisk: VDisk;
};
type Progress = { done: number; total: number; chunk: number; bytes_per_second: number; phase: string };
export type Status = {
  plan: string; disk: number; running: boolean; step: number; steps: number; summary: string; stage: string;
  progress: Progress | null; log: string[]; error: string | null; finished: boolean; paused: boolean;
};
type Assessment = { decision: string; explanation: string; actions: string[]; safe: boolean };
type Open = { record: { id: string; summary: string; target: string; stage: string; state: string; started: number; message: string }; assessment: Assessment; active: boolean };

/** A request from the Operation card: added to the queue, or used to fill the form. */
export type Incoming = { disk: number; op: Partial<Op> & { op: Op["op"] }; fill?: boolean };

const FS_COLOR: Record<string, string> = { NTFS: "var(--series)", exFAT: "#0e97a8", FAT32: "#c98a12", FAT16: "#b07a20", FAT12: "#a07030" };
const MOVABLE = ["NTFS", "FAT12", "FAT16", "FAT32", "exFAT"];
const NAMES: Record<Op["op"], string> = {
  create: "Create", delete: "Delete", format: "Format", resize: "Resize", move: "Move",
  label: "Change label", letter: "Change drive letter", unletter: "Remove drive letter",
};

/** The operations the planner offers for a partition, following the capability registry. */
function actionsOf(p: VPart): Op["op"][] {
  return [
    ...((p.fs === "NTFS" || p.fs === "exFAT") && !p.encrypted && !p.logical ? ["resize" as const] : []),
    ...(MOVABLE.includes(p.fs) && p.ordinary && !p.planned && !p.logical && !p.encrypted ? ["move" as const] : []),
    "format", "delete",
    // Only file systems this app reads can be relabelled; others (ext4, APFS…) are only named.
    ...(MOVABLE.includes(p.fs) ? ["label" as const] : []),
    "letter",
    ...(p.letter ? ["unletter" as const] : []),
  ];
}

const partName = (p: VPart) => `${p.letter ? `${p.letter}: ` : ""}${p.label || p.kind}`;

function Severity({ issues }: { issues: Issue[] }) {
  if (!issues.length) return null;
  return (
    <ul className="issues">
      {issues.map((i, n) => (
        <li key={n} className={`sev-${i.severity}`}>{i.severity === "error" ? "✕" : i.severity === "warning" ? "⚠" : "ℹ"} {i.message}</li>
      ))}
    </ul>
  );
}

/** A disk's layout as a bar. With `base`, new, moved and resized partitions are marked. */
function LayoutBar({ disk, base, title, picked, onPick }: {
  disk: VDisk; base?: VDisk; title: string; picked?: string; onPick?: (key: string) => void;
}) {
  const segments: ({ free: Span } | { part: VPart })[] = [];
  let cursor = 0;
  for (const p of [...disk.parts].sort((a, b) => a.offset - b.offset)) {
    if (p.offset - cursor >= MIB) segments.push({ free: { offset: cursor, length: p.offset - cursor } });
    segments.push({ part: p });
    cursor = Math.max(cursor, p.offset + p.length);
  }
  if (disk.size - cursor >= MIB) segments.push({ free: { offset: cursor, length: disk.size - cursor } });
  const mark = (p: VPart) => {
    if (!base) return "";
    const b = base.parts.find((q) => q.key === p.key);
    if (!b) return "new";
    if (b.offset !== p.offset) return b.length !== p.length ? "moved, resized" : "moved";
    if (b.length !== p.length) return "resized";
    if (b.fs !== p.fs || b.label !== p.label || b.letter !== p.letter) return "changed";
    return "";
  };
  return (
    <div className="plan-layout">
      <small>{title}</small>
      <div className="plan-bar">
        {segments.map((s, i) => "free" in s ? (
          <div key={`f${i}`} className="plan-seg free" style={{ flexGrow: s.free.length / disk.size }} title={`Free ${size(s.free.length)} at ${Math.round(s.free.offset / MIB)} MB`}>
            <small>{s.free.length / disk.size > 0.06 ? `Free ${size(s.free.length)}` : ""}</small>
          </div>
        ) : (
          <button type="button" key={s.part.key}
            className={`plan-seg ${picked === s.part.key ? "on" : ""} ${mark(s.part) ? "changed" : ""}`}
            style={{ flexGrow: Math.max(s.part.length / disk.size, 0.004), borderTopColor: FS_COLOR[s.part.fs] ?? "var(--muted)" }}
            title={`${partName(s.part)} · ${size(s.part.length)} ${s.part.fs} at ${Math.round(s.part.offset / MIB)} MB${mark(s.part) ? ` · ${mark(s.part)}` : ""}`}
            onClick={() => onPick?.(s.part.key)} disabled={!onPick}>
            <b>{partName(s.part)}</b>
            <small>{size(s.part.length)} {s.part.fs}</small>
            {mark(s.part) && <small className="tag">{mark(s.part)}</small>}
          </button>
        ))}
      </div>
    </div>
  );
}

/** Used space along a volume, from its allocation bins. */
function AllocationMap({ fs }: { fs: FsInfo }) {
  const a = fs.allocation;
  if (!a || !a.bins.length) return null;
  const per = a.bin_clusters;
  return (
    <div className="alloc" title={`Used ${size(a.used * fs.cluster)} (${a.source === "driver" ? "from the NTFS driver" : "read from the disk"})`}>
      {a.bins.map((b, i) => <i key={i} style={{ opacity: 0.15 + 0.85 * Math.min(1, b / per) }} />)}
    </div>
  );
}

function AnalysisView({ a }: { a: Analysis }) {
  const t = a.timings;
  return (
    <div className="plan-analysis">
      <p>
        <b>{a.table.style}</b> partition table{a.table.style === "GPT" && (a.table.backup_ok ? ", backup copy intact" : ", backup copy NOT intact")}.
        {" "}Read in {t.total_ms.toFixed(0)} ms: drive list {t.discovery_ms.toFixed(0)} ms, table {t.table_ms.toFixed(0)} ms,
        file systems {t.filesystems_ms.toFixed(0)} ms, allocation {t.allocation_ms.toFixed(0)} ms.
      </p>
      <Severity issues={a.table.issues} />
      <table className="plan-table">
        <thead><tr><th>Partition</th><th>At</th><th>Size</th><th>File system</th><th>Used / smallest</th><th>Allocation</th><th>Checks</th></tr></thead>
        <tbody>
          {[...a.partitions].sort((x, y) => x.entry.offset - y.entry.offset).map((p) => (
            <tr key={p.entry.offset}>
              <td>{p.letter ? `${p.letter}: ` : ""}{p.label || p.entry.kind}{p.locked ? " (locked)" : ""}</td>
              <td>{Math.round(p.entry.offset / MIB)} MB</td>
              <td>{size(p.entry.length)}</td>
              <td title={p.capabilities.map((c) => `${c.level === "supported" ? "✓" : "✗"} ${c.capability}: ${c.how}`).join("\n")}>
                {p.fs.kind === "Unknown" ? (p.windows_fs || "—") : p.fs.kind}
                <small>{p.capabilities.filter((c) => c.level === "supported").map((c) => c.capability.replace(/_/g, " ")).join(", ") || "nothing offered"}</small>
              </td>
              <td>
                {p.fs.allocation ? size(p.fs.allocation.used * p.fs.cluster) : "—"}
                {p.fs.min_size != null && p.fs.kind === "NTFS" && <small>shrinks to about {size(p.fs.min_size)}</small>}
              </td>
              <td><AllocationMap fs={p.fs} /></td>
              <td>{p.fs.issues.length ? <Severity issues={p.fs.issues} /> : p.fs.kind === "Unknown" ? "—" : "✓ consistent"}</td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

/** Progress of a running plan or recovery, with Pause for moves. */
export function RunStatus({ s }: { s: Status }) {
  const p = s.progress;
  const seconds = useElapsed(s.running);
  return (
    <div className="plan-status">
      <b>{s.running ? `Step ${s.step} of ${s.steps}: ${s.summary}` : s.finished ? "Finished and verified." : s.paused ? "Paused." : "Stopped."}</b>
      {s.running && <small>{s.stage}</small>}
      {s.running && p && (
        <>
          <PixelBar task live value={p.total > 0 ? (100 * p.done) / p.total : null} label="Plan progress" />
          <small>
            {p.phase === "verifying" ? "Verifying" : "Copying"} {size(p.done)} of {size(p.total)}
            {p.bytes_per_second > 0 && ` · ${(p.bytes_per_second / MIB).toFixed(0)} MB/s · chunks of ${size(p.chunk)}`}
            {` · ${clock(seconds)} so far`}
            {p.bytes_per_second > 0 && p.total > p.done && ` · about ${clock((p.total - p.done) / p.bytes_per_second)} left in this step`}
          </small>
          <button type="button" onClick={() => invoke("plan_pause")}>Pause at the next checked point</button>
        </>
      )}
      {s.error && <div className="sev-error">{s.error}</div>}
      <details>
        <summary>Log</summary>
        <pre>{s.log.join("\n")}</pre>
      </details>
    </div>
  );
}

function usePlanStatus(active: boolean, onEnd: (s: Status) => void) {
  const [status, setStatus] = useState<Status | null>(null);
  const end = useRef(onEnd);
  end.current = onEnd;
  useEffect(() => {
    if (!active) return;
    const timer = setInterval(async () => {
      const s = await invoke<Status | null>("plan_status").catch(() => null);
      setStatus(s);
      if (s && !s.running) {
        clearInterval(timer);
        end.current(s);
      }
    }, 300);
    return () => clearInterval(timer);
  }, [active]);
  return [status, setStatus] as const;
}

/** Interrupted operations found in the journal, and what can safely be done about each. */
export function OperationsRecovery({ onChanged }: { onChanged: () => void }) {
  const [open, setOpen] = useState<Open[]>([]);
  const [message, setMessage] = useState("");
  const [running, setRunning] = useState(false);
  const load = useCallback(() => {
    invoke<Open[]>("operations_open").then(setOpen).catch(() => {});
  }, []);
  useEffect(() => {
    load();
    const timer = setInterval(load, 5000);
    return () => clearInterval(timer);
  }, [load]);
  const [status] = usePlanStatus(running, (s) => {
    setRunning(false);
    setMessage(s.finished ? "Resumed and verified." : s.error ?? "");
    load();
    onChanged();
  });
  const act = async (o: Open, action: string) => {
    const warn: Record<string, string> = {
      resume: "Resume this operation? It continues from its last checked point. Keep the drive connected.",
      "restore-entry": "Put the partition back in the table exactly where it was?",
      dismiss: o.assessment.safe ? "Close this record?" : "Close this record without repairing anything? The volume stays as it is now, which is NOT safe to use.",
    };
    if (warn[action] && !window.confirm(warn[action])) return;
    try {
      const text = await invoke<string>("operation_recover", { id: o.record.id, action });
      setMessage(text);
      if (action === "resume") setRunning(true);
      load();
      onChanged();
    } catch (e) {
      setMessage(String(e));
    }
  };
  const label: Record<string, string> = { resume: "Resume", verify: "Verify", "restore-entry": "Restore the partition entry", dismiss: "Close record" };
  if (!open.length && !running && !message) return null;
  return (
    <div className="card recovery-card">
      <h2>⚠ Interrupted operations</h2>
      {open.map((o) => (
        <div key={o.record.id} className="recovery-item">
          <b>{o.record.summary}</b> <small>{o.record.target}</small>
          <small>Started {new Date(o.record.started * 1000).toLocaleString()} · reached “{o.record.stage}” · {o.record.state}{o.record.message && ` · ${o.record.message}`}</small>
          <p className={o.assessment.safe ? "" : "sev-warning"}>{o.assessment.explanation}</p>
          <div className="row">
            {o.assessment.actions.map((a) => (
              <button key={a} type="button" className={a === "dismiss" ? "" : "danger"} disabled={running || o.active} onClick={() => act(o, a)}>{label[a] ?? a}</button>
            ))}
          </div>
        </div>
      ))}
      {running && status && <RunStatus s={status} />}
      {message && <small>{message}</small>}
    </div>
  );
}

type ExfatUndo = { id: string; disk: number; offset: number; what: string; time: number };

/** exFAT resizes that stopped part-way, each with the undo record that puts the volume back. */
export function ExfatRollback({ onChanged }: { onChanged: () => void }) {
  const [open, setOpen] = useState<ExfatUndo[]>([]);
  const [message, setMessage] = useState("");
  const [busy, setBusy] = useState(false);
  const load = useCallback(() => { invoke<ExfatUndo[]>("exfat_pending").then(setOpen).catch(() => {}); }, []);
  useEffect(() => {
    load();
    const timer = setInterval(load, 5000);
    return () => clearInterval(timer);
  }, [load]);
  const rollback = async (u: ExfatUndo) => {
    if (!window.confirm(`Roll back the ${u.what} on disk ${u.disk}? The saved file system sectors are written back, so the volume is exactly as it was before. Keep the drive connected.`)) return;
    setBusy(true);
    try {
      setMessage(await invoke<string>("exfat_rollback", { id: u.id }));
    } catch (e) {
      setMessage(String(e));
    }
    setBusy(false);
    load();
    onChanged();
  };
  if (!open.length && !message) return null;
  return (
    <div className="card recovery-card">
      <h2>⚠ Interrupted exFAT resize</h2>
      {open.map((u) => (
        <div key={u.id} className="recovery-item">
          <b>{u.what}</b> <small>Disk {u.disk}, partition at {(u.offset / 1048576).toFixed(0)} MB · {new Date(u.time * 1000).toLocaleString()}</small>
          <p className="sev-warning">The volume cannot be mounted until this is rolled back.</p>
          <div className="row">
            <button type="button" className="danger" disabled={busy} onClick={() => rollback(u)}>Roll back</button>
          </div>
        </div>
      ))}
      {message && <small>{message}</small>}
    </div>
  );
}

/** The registry of what this app can do with each file system. */
export function CapabilityTable({ onClose }: { onClose: () => void }) {
  const [rows, setRows] = useState<{ fs: string; capabilities: Support[] }[]>([]);
  useEffect(() => { invoke<typeof rows>("storage_capabilities").then(setRows).catch(() => {}); }, []);
  const ref = useRef<HTMLDialogElement>(null);
  useEffect(() => { if (!ref.current?.open) ref.current?.showModal(); }, []);
  const caps = rows[0]?.capabilities.map((c) => c.capability) ?? [];
  return (
    <dialog ref={ref} className="popup wide" onClose={onClose}>
      <h2>What this app can do with each file system</h2>
      <small>Hover a mark for how it is done or why it is not offered. Only what is marked ✓ is ever offered.</small>
      <table className="plan-table">
        <thead><tr><th />{caps.map((c) => <th key={c}>{c.replace("_", " ")}</th>)}</tr></thead>
        <tbody>
          {rows.map((r) => (
            <tr key={r.fs}>
              <th>{r.fs}</th>
              {r.capabilities.map((c) => (
                <td key={c.capability} title={c.how} className={c.level === "supported" ? "ok" : "no"}>
                  {c.level === "supported" ? (c.online ? "✓" : "✓ offline") : "✗"}
                </td>
              ))}
            </tr>
          ))}
        </tbody>
      </table>
      <button type="button" onClick={onClose}>Close</button>
    </dialog>
  );
}

type Form = { target: string; action: Op["op"]; sizeMb: string; offsetMb: string; fs: string; label: string; letter: string; editing: number | null };
const emptyForm: Form = { target: "", action: "create", sizeMb: "", offsetMb: "", fs: "NTFS", label: "", letter: "", editing: null };

/** The operation planner for one disk: queue, preview, validation, execution. */
export default function Planner({ disk, incoming, onIncomingUsed, onChanged, onClose }: {
  disk: number; incoming: Incoming | null; onIncomingUsed: () => void; onChanged: () => void; onClose: () => void;
}) {
  const [analysis, setAnalysis] = useState<Analysis | null>(null);
  const [error, setError] = useState("");
  const [queue, setQueueRaw] = useState<Op[]>([]);
  const [history, setHistory] = useState<Op[][]>([]);
  const [plan, setPlan] = useState<Plan | null>(null);
  const [form, setForm] = useState<Form>(emptyForm);
  const [note, setNote] = useState("");
  const [confirming, setConfirming] = useState(false);
  const [protectedOk, setProtectedOk] = useState(false);
  const [running, setRunning] = useState(false);
  const [showAnalysis, setShowAnalysis] = useState(false);
  const [checked, setChecked] = useState<Plan | null>(null);

  const base = analysis?.vdisk;
  const storageKey = base ? `plan:${base.id}` : "";

  const analyse = useCallback(() => {
    setError("");
    invoke<Analysis>("storage_analyze", { disk })
      .then((a) => {
        setAnalysis(a);
        const saved = localStorage.getItem(`plan:${a.vdisk.id}`);
        setQueueRaw(saved ? (JSON.parse(saved) as Op[]) : []);
      })
      .catch((e) => setError(String(e)));
  }, [disk]);
  useEffect(analyse, [analyse]);

  const setQueue = (next: Op[], remember = true) => {
    if (remember) setHistory((h) => [...h.slice(-49), queue]);
    setQueueRaw(next);
    setChecked(null);
    if (storageKey) {
      if (next.length) localStorage.setItem(storageKey, JSON.stringify(next));
      else localStorage.removeItem(storageKey);
    }
  };

  // The preview: the queue applied to the analysed layout, instantly.
  useEffect(() => {
    if (!base) return;
    invoke<Plan>("plan_simulate", { base, ops: queue }).then(setPlan).catch((e) => setError(String(e)));
  }, [base, queue]);

  const proposed = plan?.layouts.length ? plan.layouts[plan.layouts.length - 1] : base;
  const free = proposed ? gaps(proposed.usable, [...proposed.parts, ...proposed.reserved.map(([offset, length]) => ({ offset, length }))]) : [];

  // Requests from the Operation card.
  useEffect(() => {
    if (!incoming || incoming.disk !== disk || !proposed) return;
    onIncomingUsed();
    const op = incoming.op;
    if (incoming.fill || !("key" in op) && op.op !== "create") {
      const p = proposed.parts.find((q) => q.key === op.key);
      if (p && !actionsOf(p).includes(op.op)) {
        setNote(`${NAMES[op.op]} is not offered for ${partName(p)}: ${p.fs ? `${p.fs} does not support it here` : "it has no file system this app recognises"}.`);
      }
      setForm({ ...emptyForm, target: op.key ?? "", action: p && actionsOf(p).includes(op.op) ? op.op : p ? actionsOf(p)[0] : op.op, offsetMb: p ? String(Math.round(p.offset / MIB)) : "", sizeMb: p ? String(Math.round(p.length / MIB)) : "" });
      return;
    }
    let full: Op | null = null;
    if (op.op === "create") {
      const length = op.length ?? free.reduce((m, g) => Math.max(m, g.length), 0);
      const fit = firstFit(free, length);
      if (!fit) { setNote("There is no free space that size in the planned layout."); return; }
      full = { op: "create", key: `new${Date.now()}`, offset: fit.offset, length, fs: op.fs ?? "NTFS", label: op.label ?? "" };
    } else {
      full = op as Op;
    }
    setQueue([...queue, full]);
    setNote(`Added to the plan: ${NAMES[full.op]}. Nothing changes until you apply the plan.`);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [incoming, proposed]);

  const target = proposed?.parts.find((p) => p.key === form.target);
  const gap = form.target.startsWith("gap:") ? free.find((g) => `gap:${g.offset}` === form.target) : undefined;
  const actions: Op["op"][] = gap ? ["create"] : target ? actionsOf(target) : [];

  const pick = (key: string) => {
    const p = proposed?.parts.find((q) => q.key === key);
    const g = free.find((x) => `gap:${x.offset}` === key);
    const allowed = p ? actionsOf(p) : [];
    setForm({
      ...emptyForm, target: key,
      // Keep the chosen operation when the new target allows it.
      action: g ? "create" : allowed.includes(form.action) ? form.action : allowed[0] ?? "format",
      sizeMb: p ? String(Math.round(p.length / MIB)) : g ? String(Math.floor(g.length / MIB)) : "",
      offsetMb: p ? String(Math.round(p.offset / MIB)) : g ? String(Math.round(g.offset / MIB)) : "",
      fs: "NTFS", label: p?.label ?? "", letter: "",
    });
  };

  function build(): Op | string {
    const key = form.target;
    switch (form.action) {
      case "create": {
        const offset = mb(form.offsetMb), length = mb(form.sizeMb);
        if (offset == null || length == null) return "Enter where it starts and its size, in whole MB.";
        return { op: "create", key: form.editing != null && queue[form.editing]?.op === "create" ? queue[form.editing].key : `new${Date.now()}`, offset, length, fs: form.fs, label: form.label };
      }
      case "resize": { const length = mb(form.sizeMb); return length == null ? "Enter the new size in whole MB." : { op: "resize", key, length }; }
      case "move": { const offset = mb(form.offsetMb); return offset == null ? "Enter the new start in whole MB." : { op: "move", key, offset }; }
      case "format": return { op: "format", key, fs: form.fs, label: form.label };
      case "delete": return { op: "delete", key };
      case "label": return { op: "label", key, label: form.label };
      case "letter": return { op: "letter", key, letter: form.letter.toUpperCase() };
      case "unletter": return { op: "unletter", key };
    }
  }

  const add = () => {
    const op = build();
    if (typeof op === "string") { setNote(op); return; }
    if (form.editing != null) {
      const next = [...queue];
      next[form.editing] = op;
      setQueue(next);
      setNote("Operation changed.");
    } else {
      setQueue([...queue, op]);
      setNote("Added. Nothing changes until you apply the plan.");
    }
    setForm({ ...emptyForm, target: form.target, action: form.action });
  };

  const edit = (i: number) => {
    const op = queue[i];
    // The form shows the layout before this operation.
    const before = i === 0 ? base : plan?.layouts[i - 1];
    const p = before?.parts.find((q) => q.key === op.key);
    setForm({
      editing: i, action: op.op, target: op.op === "create" ? "" : op.key,
      sizeMb: op.op === "create" || op.op === "resize" ? String(Math.round(op.length / MIB)) : p ? String(Math.round(p.length / MIB)) : "",
      offsetMb: op.op === "create" || op.op === "move" ? String(Math.round(op.offset / MIB)) : p ? String(Math.round(p.offset / MIB)) : "",
      fs: op.op === "create" || op.op === "format" ? op.fs : "NTFS",
      label: op.op === "create" || op.op === "format" || op.op === "label" ? op.label : "",
      letter: op.op === "letter" ? op.letter : "",
    });
  };

  const reorder = async (i: number, by: -1 | 1) => {
    if (!base || !plan) return;
    const next = swap(queue, i, by);
    const tried = await invoke<Plan>("plan_simulate", { base, ops: next });
    if (plan.valid && !tried.valid) {
      const first = tried.steps.flatMap((s) => s.issues).concat(tried.issues).find((x) => x.severity === "error");
      setNote(`That order does not work: ${first?.message ?? "the plan would be invalid"}`);
      return;
    }
    setQueue(next);
  };

  const check = async () => {
    setNote("Checking against the disk as it is now…");
    try {
      const fresh = await invoke<Plan>("plan_validate", { disk, ops: queue });
      setChecked(fresh);
      setNote(fresh.valid ? "The plan is valid against the disk as it is now." : "The plan has problems; see each step.");
    } catch (e) {
      setNote(String(e));
    }
  };

  const [status, setStatus] = usePlanStatus(running, (s) => {
    setRunning(false);
    const done = s.finished ? queue.length : Math.max(0, s.step - 1);
    setQueue(queue.slice(done), false);
    setHistory([]);
    analyse();
    onChanged();
  });

  const apply = async () => {
    if (!base || !plan) return;
    setConfirming(false);
    try {
      setStatus(null);
      await invoke<string>("plan_execute", { disk, id: base.id, ops: queue, confirm: plan.protected ? "protected" : "yes" });
      setRunning(true);
      setNote("");
    } catch (e) {
      setNote(String(e));
    }
  };

  if (error) return <div className="card">{error} <button type="button" onClick={analyse}>Try again</button></div>;
  if (!analysis || !base || !proposed) return <div className="card">Analysing disk {disk}…</div>;
  const shown = checked ?? plan;
  const allIssues = shown ? shown.issues.filter((i) => i.code !== "plan-empty") : [];

  return (
    <div className="card planner">
      <div className="row spread">
        <h2>Plan changes to disk {disk}: {base.model}</h2>
        <div className="row">
          <button type="button" onClick={() => setShowAnalysis((v) => !v)}>{showAnalysis ? "Hide analysis" : "Show analysis"}</button>
          <button type="button" onClick={analyse} disabled={running}>Analyse again</button>
          <button type="button" onClick={onClose} disabled={running}>Close</button>
        </div>
      </div>
      <small>Pending changes are only a plan: the disk is not touched until you apply it, and everything is checked again first.</small>
      {showAnalysis && <AnalysisView a={analysis} />}
      <LayoutBar disk={base} title="Now on the disk" picked={form.target} onPick={running ? undefined : pick} />
      <LayoutBar disk={proposed} base={base} title={queue.length ? "After the plan" : "After the plan (no changes yet)"} picked={form.target} onPick={running ? undefined : pick} />
      {free.length > 0 && (
        <div className="row">
          <small>Free space in the planned layout:</small>
          {free.map((g) => (
            <button key={g.offset} type="button" className={form.target === `gap:${g.offset}` ? "on" : ""} disabled={running}
              onClick={() => pick(`gap:${g.offset}`)}>
              {size(g.length)} at {Math.round(g.offset / MIB)} MB
            </button>
          ))}
        </div>
      )}

      {!running && (form.target || form.editing != null) && (
        <div className="plan-form">
          <div className="row">
            <b>{form.editing != null ? `Change step ${form.editing + 1}` : target ? partName(target) : gap ? `Free space at ${Math.round(gap.offset / MIB)} MB` : "New partition"}</b>
            <label>Operation
              <select value={form.action} onChange={(e) => setForm({ ...form, action: e.currentTarget.value as Op["op"] })}>
                {(form.editing != null ? [form.action] : actions).map((a) => <option key={a} value={a}>{NAMES[a]}</option>)}
              </select>
            </label>
            {(form.action === "create" || form.action === "move") && (
              <label>Start at (MB)<input type="text" inputMode="numeric" value={form.offsetMb} onChange={(e) => setForm({ ...form, offsetMb: e.currentTarget.value })} /></label>
            )}
            {(form.action === "create" || form.action === "resize") && (
              <label>Size (MB)<input type="text" inputMode="numeric" value={form.sizeMb} onChange={(e) => setForm({ ...form, sizeMb: e.currentTarget.value })} /></label>
            )}
            {(form.action === "create" || form.action === "format") && (
              <label>File system
                <select value={form.fs} onChange={(e) => setForm({ ...form, fs: e.currentTarget.value })}>
                  {["NTFS", "exFAT", "FAT32"].map((f) => <option key={f}>{f}</option>)}
                </select>
              </label>
            )}
            {(form.action === "create" || form.action === "format" || form.action === "label") && (
              <label>Label<input type="text" value={form.label} onChange={(e) => setForm({ ...form, label: e.currentTarget.value })} /></label>
            )}
            {form.action === "letter" && (
              <label>Letter<input type="text" maxLength={1} value={form.letter} placeholder="F" onChange={(e) => setForm({ ...form, letter: e.currentTarget.value })} /></label>
            )}
            <button type="button" onClick={add}>{form.editing != null ? "Change it" : "Add to plan"}</button>
            {form.editing != null && <button type="button" onClick={() => setForm(emptyForm)}>Cancel</button>}
          </div>
          {target && form.action === "resize" && target.min_length != null && (
            <small>Smallest about {size(target.min_length)} (estimated from its used space; NTFS has the final say). It can grow only into free space directly after it.</small>
          )}
          {target && form.action === "move" && (
            <small>The volume is unmounted while it moves; close every file on it first. It moves to any free space that holds {size(target.length)}, on 1 MB boundaries.</small>
          )}
          {target && !actions.includes("resize") && target.fs && !["NTFS", "exFAT"].includes(target.fs) && (
            <small>{target.fs} cannot be resized here: {analysis.partitions.find((p) => `p${p.entry.offset}` === target.key)?.capabilities.find((c) => c.capability === "shrink")?.how ?? "not supported."}</small>
          )}
        </div>
      )}
      {note && <small className="plan-note">{note}</small>}

      {queue.length > 0 && (
        <ol className="plan-queue">
          {queue.map((op, i) => {
            const s = shown?.steps[i];
            return (
              <li key={i} className={s?.issues.some((x) => x.severity === "error") ? "bad" : ""}>
                <div className="row spread">
                  <div>
                    <b>{s?.summary ?? NAMES[op.op]}</b>
                    <small>{s?.target}</small>
                  </div>
                  <div className="row">
                    {s && <span className={`badge ${s.mode}`}>{s.mode === "offline" ? "Volume offline while it runs" : "Online"}</span>}
                    {s?.destructive && <span className="badge danger">Erases data</span>}
                    {s && <span className="badge">{s.reboot ? "Would need a restart: not available" : "No restart"}</span>}
                    <button type="button" aria-label="Earlier" disabled={running || i === 0} onClick={() => reorder(i, -1)}>▲</button>
                    <button type="button" aria-label="Later" disabled={running || i === queue.length - 1} onClick={() => reorder(i, 1)}>▼</button>
                    <button type="button" disabled={running} onClick={() => edit(i)}>Edit</button>
                    <button type="button" aria-label="Remove" disabled={running} onClick={() => setQueue(queue.filter((_, j) => j !== i))}>✕</button>
                  </div>
                </div>
                {s && s.consequences.length > 0 && <small>{s.consequences.join(" ")}</small>}
                {s && <Severity issues={s.issues} />}
              </li>
            );
          })}
        </ol>
      )}
      <Severity issues={allIssues} />
      <div className="row">
        <button type="button" disabled={running || !history.length} onClick={() => { setQueueRaw(history[history.length - 1]); setHistory(history.slice(0, -1)); }}>Undo</button>
        <button type="button" disabled={running || !queue.length} onClick={() => setQueue([])}>Clear plan</button>
        <button type="button" disabled={running || !queue.length} onClick={check}>Check against the disk now</button>
        <button type="button" className="danger" disabled={running || !plan?.valid} onClick={() => { setProtectedOk(false); setConfirming(true); }}>
          Apply {queue.length} operation{queue.length === 1 ? "" : "s"}…
        </button>
      </div>
      {(running || status) && status && <RunStatus s={status} />}

      {confirming && plan && (
        <ConfirmPlan plan={plan} disk={base} queue={queue} protectedOk={protectedOk} setProtectedOk={setProtectedOk}
          onCancel={() => setConfirming(false)} onProceed={apply} />
      )}
    </div>
  );
}

function ConfirmPlan({ plan, disk, queue, protectedOk, setProtectedOk, onCancel, onProceed }: {
  plan: Plan; disk: VDisk; queue: Op[]; protectedOk: boolean; setProtectedOk: (v: boolean) => void;
  onCancel: () => void; onProceed: () => void;
}) {
  const ref = useRef<HTMLDialogElement>(null);
  const gate = useSafetyGate(disk.number);
  useEffect(() => { if (!ref.current?.open) ref.current?.showModal(); }, []);
  const moves = plan.steps.reduce((n, s) => n + s.moves, 0);
  return (
    <dialog ref={ref} className="popup wide" onClose={onCancel}>
      <h2>⚠ Apply {queue.length} operation{queue.length === 1 ? "" : "s"} to disk {disk.number}: {disk.model} ({size(disk.size)})?</h2>
      <ol>
        {plan.steps.map((s, i) => (
          <li key={i}>
            <b>{s.summary}</b>{s.destructive && <span className="badge danger">Erases data</span>}
            {s.mode === "offline" && <span className="badge offline">Volume offline while it runs</span>}
            <small>{s.target}</small>
            {s.consequences.map((c, j) => <Fragment key={j}><small>{c}</small></Fragment>)}
          </li>
        ))}
      </ol>
      <p>
        Each step is recorded before it starts and checked after it ends; the plan stops at the first step that fails.
        {moves >= MIB && ` About ${size(moves)} of data will be moved. Keep the drive connected and the computer on.`}
        {" "}Back up first: no partition program can promise that nothing is lost if the drive itself fails.
      </p>
      {plan.protected && (
        <label className="check">
          <input type="checkbox" checked={protectedOk} onChange={(e) => setProtectedOk(e.currentTarget.checked)} />
          I understand this changes a protected partition (boot, recovery or reserved), and a computer or tool relying on it may stop working.
        </label>
      )}
      {gate.view}
      <div className="row">
        <button type="button" className="danger" autoFocus={!gate.needed} disabled={(plan.protected && !protectedOk) || !gate.ready} onClick={onProceed}>Proceed</button>
        <button type="button" onClick={onCancel}>Cancel</button>
      </div>
    </dialog>
  );
}
