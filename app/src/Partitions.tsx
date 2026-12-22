import PixelBar from "./PixelBar";
import { Fragment, useCallback, useEffect, useRef, useState } from "react";
import { clock } from "./backupShared";
import { invoke } from "@tauri-apps/api/core";
import { resizeRange } from "./resize";
import { currentSettings } from "./settings";
import { sized } from "./units";
import { useSafetyGate } from "./SafetyGate";
import Planner, { CapabilityTable, ExfatRollback, OperationsRecovery, type Incoming } from "./Planner";

type Part = {
  number: number; offset: number; size: number; type: string; letter: string;
  label: string; fs: string; free: number | null; locked: boolean;
  /** Windows runs from it: resize, split and label only. */
  windows?: boolean;
  /** The file system named from its own signatures when Windows does not mount it (ext4, APFS…). */
  detected?: string;
  /** The partition type in words, from the public GPT and MBR type lists. */
  type_name?: string;
};
type Region = { offset: number; size: number };
type Disk = {
  number: number; id: string; model: string; size: number; style: string; system: boolean;
  readonly: boolean; largest_free: number; partitions: Part[];
  /** Unallocated space where a partition can go, in disk order. */
  free?: Region[];
  /** Windows keeps the disk offline, so its volumes are not mounted. */
  offline?: boolean;
  /** Another disk with the same disk ID: this one is an exact copy of it. */
  duplicate_of?: number | null;
  /** False when the disk did not answer within a few seconds. */
  responding?: boolean;
  /** Listed from its last answer, because it is answering slowly. */
  slow?: boolean;
  /** Why the disk is only read: a dynamic disk or a Storage Spaces member, or "". */
  managed?: string;
};

const gb = (b: number) => sized(b, () => (b >= 1e9 ? `${(b / 1073741824).toFixed(1)} GB` : `${Math.round(b / 1048576)} MB`));
const name = (p: Part) => `${p.letter ? `${p.letter}: ` : ""}${p.label || p.type}`;
const NAMES: Record<string, string> = {
  format: "Format (erases the partition)", delete: "Delete (erases the partition)", resize: "Resize",
  letter: "Change drive letter", label: "Change label", create: "Create partition",
  initialize: "Initialise disk", unletter: "Remove drive letter",
  split: "Create partition here (takes space from this one)",
  online: "Bring the disk online",
};

/** Why Windows keeps this disk offline, or "" when it is online. */
const offlineWhy = (disk: Disk) =>
  !disk.offline ? ""
    : disk.duplicate_of != null
      ? `Windows keeps this disk offline because it has the same disk ID as disk ${disk.duplicate_of}: it is an exact copy of it. Partitions on it get no drive letter, and new ones do not show up, until it has an ID of its own.`
      : "Windows keeps this disk offline, so its partitions get no drive letter.";

/**
 * A block's share of the disk row, at least 8%. Scaled by 100 because flex-grow
 * values that add up to less than 1 would leave part of the row empty.
 */
/** Width in proportion to the disk, so what is drawn is the space it takes. */
const share100 = (size: number, of: number) => (100 * size) / of;

type Menu = {
  x: number; y: number; disk: Disk; part?: Part; region?: Region;
  /** MB a pending shrink of `part` gives up: the menu is for that space. */
  freed?: number;
};

/** Partition types Windows treats as ordinary data. Anything else is protected. */
const ORDINARY = ["Basic", "IFS", "FAT32", "FAT32 XINT13", "XINT13"];
const isProtected = (part?: Part) => !!part && !ORDINARY.includes(part.type);

/** Why changes are off for this disk or partition, or "" when they are allowed. */
const blocked = (disk: Disk, part?: Part) =>
  disk.responding === false ? "This disk is not responding, so Windows cannot change it right now."
  : disk.system && currentSettings().lockWindowsDisk ? "Changes to the Windows disk are turned off in Settings."
  : disk.readonly ? "This disk is read-only."
  : disk.managed ? disk.managed
  // On the Windows disk, its System, Reserved and Recovery partitions are locked; the
  // partition Windows runs from is limited to resize and label (see actionsFor).
  : disk.system ? (part && (isProtected(part) || (part.locked && !part.windows))
    ? `The ${part.type} partition of the Windows disk is locked.` : "")
    : part?.locked ? "Windows is using this partition, so it is locked." : "";

/** NTFS resizes through Windows; exFAT through this app's own code, which writes the disk
 * directly and so is not used on the Windows disk. */
const canResize = (disk: Disk, part: Part) => part.fs === "NTFS" || part.fs === "ReFS" || (part.fs === "exFAT" && !disk.system);
/** Split takes space from the partition, which ReFS cannot give up. */
const canSplit = (disk: Disk, part: Part) => canResize(disk, part) && part.fs !== "ReFS";

const actionsFor = (disk: Disk, part?: Part) =>
  disk.offline ? ["online", ...(part ? ["delete"] : [])]
  : disk.style === "RAW" ? ["initialize"]
    : !part ? ["create"]
      : part.windows ? [...(canResize(disk, part) ? ["resize"] : []), ...(canSplit(disk, part) ? ["split"] : []), "label"]
      : isProtected(part) ? ["format", "delete"]
      : [...(canResize(disk, part) ? ["resize"] : []), ...(canSplit(disk, part) ? ["split"] : []), "format", "letter",
        ...(part.letter ? ["unletter"] : []), "label", "delete"];

/** A window over the page. Esc or Close dismisses it. */
function Popup({ onClose, children, close = "Close" }: { onClose: () => void; children: React.ReactNode; close?: string }) {
  const ref = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    if (!ref.current?.open) ref.current?.showModal();
  }, []);
  return (
    <dialog ref={ref} className="popup" onClose={onClose}>
      {children}
      <button type="button" onClick={onClose}>{close}</button>
    </dialog>
  );
}

/**
 * Windows reports no progress for these operations, so the percentage is estimated
 * from the time elapsed. It stays below 100 until the operation has really finished.
 */
function Progress({ done, steps = false }: { done: boolean; steps?: boolean }) {
  const [seconds, setSeconds] = useState(0);
  const [step, setStep] = useState<{ step: string; seconds: number } | null>(null);
  useEffect(() => {
    if (done) return;
    const timer = setInterval(() => setSeconds((s) => s + 0.5), 500);
    return () => clearInterval(timer);
  }, [done]);
  useEffect(() => {
    if (done || !steps) return;
    const timer = setInterval(() => invoke<typeof step>("partition_step").then(setStep).catch(() => {}), 1000);
    return () => clearInterval(timer);
  }, [done, steps]);
  const percent = done ? 100 : Math.floor(95 * (1 - Math.exp(-seconds / 20)));
  return (
    <div>
      <PixelBar task live={!done} value={percent} label="Partition operation" />
      <small>
        {done ? "100%" : step ? `${step.step}… ${step.seconds} s` : `About ${percent}% (estimated)`}
        {!done && ` · ${clock(seconds)} so far`}
        {!done && step && step.seconds >= 20 &&
          " — the drive is answering slowly. Keep it plugged in; this can take several minutes."}
      </small>
    </div>
  );
}

/** Why a partition cannot take the free space after it, or "" when it can. */
function noExtend(disk: Disk, part: Part) {
  if (blocked(disk, part)) return blocked(disk, part);
  if (!canResize(disk, part)) return part.fs === "exFAT"
    ? "On the Windows disk only NTFS can be resized and extended."
    : `Only NTFS and exFAT can be resized and extended, and ReFS extended; this is ${part.fs || part.detected || "unreadable"}.`;
  const { current, max } = resizeRange(part, disk.partitions, disk.size);
  return max - current < 8 ? "There is no free space directly after this partition." : "";
}

/** The draggable right edge of the selected partition. Dragging 300 px covers the whole range. */
function Edge({ disk, part, value, onStart, onChange }: {
  disk: Disk; part: Part; value: string; onStart: () => void; onChange: (v: string) => void;
}) {
  const { min, current, max } = resizeRange(part, disk.partitions, disk.size);
  const now = value ? Number(value) : current;
  const set = (mb: number) => onChange(String(Math.min(max, Math.max(min, Math.round(mb)))));
  const from = useRef<{ x: number; mb: number; perPx: number } | null>(null);
  return (
    <div className="edge" role="separator" tabIndex={0} aria-orientation="vertical" aria-label="Resize partition"
      aria-valuemin={min} aria-valuemax={max} aria-valuenow={now}
      title="Drag left to shrink, right to grow. Arrow keys work too."
      onPointerDown={(e) => {
        e.currentTarget.setPointerCapture(e.pointerId);
        // The bar's whole width stands for the whole disk, so the edge stays under the mouse.
        const bar = e.currentTarget.closest(".parts")?.clientWidth || 800;
        from.current = { x: e.clientX, mb: now, perPx: disk.size / 1048576 / bar };
        onStart();
      }}
      onPointerMove={(e) => {
        if (from.current) set(from.current.mb + (e.clientX - from.current.x) * from.current.perPx);
      }}
      onPointerUp={() => { from.current = null; }}
      onPointerCancel={() => { from.current = null; }}
      onKeyDown={(e) => {
        if (e.key !== "ArrowLeft" && e.key !== "ArrowRight") return;
        e.preventDefault();
        onStart();
        set(now + (e.key === "ArrowLeft" ? -1 : 1) * Math.max(1, Math.round((max - min) / 100)));
      }}>
      ⋮
      {value && <span>{gb(now * 1048576)}</span>}
    </div>
  );
}

/** Step or type the new size. Only the end of a partition can move. */
function Resize({ disk, part, value, onChange }: {
  disk: Disk; part: Part; value: string; onChange: (v: string) => void;
}) {
  const { min, current, max } = resizeRange(part, disk.partitions, disk.size);
  const now = value ? Number(value) : current;
  const set = (mb: number) => onChange(String(Math.min(max, Math.max(min, Math.round(mb)))));
  const step = Math.min(1024, Math.max(1, Math.round((max - min) / 100)));
  return (
    <div>
      <div className="row">
        <button type="button" aria-label="Make smaller" disabled={now <= min} onClick={() => set(now - step)}>◀ Smaller</button>
        <button type="button" aria-label="Make bigger" disabled={now >= max} onClick={() => set(now + step)}>Bigger ▶</button>
      </div>
      <div className="row">
        <label>
          New size in MB
          <input type="text" inputMode="numeric" value={value} placeholder={String(current)}
            onChange={(e) => onChange(e.currentTarget.value)} />
        </label>
        <small>
          Now {gb(current * 1048576)} → {gb(now * 1048576)}. Smallest {gb(min * 1048576)} (space in use),
          largest {gb(max * 1048576)} (free space right after it). Files in the way are moved first.
        </small>
      </div>
    </div>
  );
}

/** The same change as a planner operation, or null when the planner does not offer it. */
function toPlan(action: string, part: Part | undefined, o: { size: string; fs: string; label: string; letter: string }): Incoming["op"] | null {
  const key = part ? `p${part.offset}` : "";
  const bytes = o.size && Number(o.size) > 0 ? Math.floor(Number(o.size)) * 1048576 : undefined;
  switch (action) {
    case "create": return { op: "create", length: bytes, fs: o.fs, label: o.label };
    case "format": return { op: "format", key, fs: o.fs, label: o.label };
    case "delete": return { op: "delete", key };
    case "resize": return bytes ? { op: "resize", key, length: bytes } : null;
    case "label": return { op: "label", key, label: o.label };
    case "letter": return o.letter ? { op: "letter", key, letter: o.letter.toUpperCase() } : null;
    case "unletter": return { op: "unletter", key };
    default: return null;
  }
}

function Operation({ disk, part, region, start, size, setSize, onDone, onPlan }: {
  disk: Disk; part?: Part; region?: Region; start?: string; size: string; setSize: (v: string) => void; onDone: () => void;
  onPlan: (op: Incoming["op"]) => void;
}) {
  const actions = actionsFor(disk, part);
  const [action, setAction] = useState(start && actions.includes(start) ? start : actions[0]);
  const [fs, setFs] = useState("NTFS");
  const [label, setLabel] = useState("");
  const [letter, setLetter] = useState("");
  const [style, setStyle] = useState("GPT");
  const [warn, setWarn] = useState(false);
  const gate = useSafetyGate(disk.number);
  const [message, setMessage] = useState("");
  const [busy, setBusy] = useState(false);

  async function apply() {
    setWarn(false);
    setBusy(true);
    setMessage("Working. Do not unplug the drive.");
    try {
      await invoke("apply_partition", {
        request: {
          action, disk: disk.number, id: disk.id, partition: part?.number,
          // Create goes in the unallocated region picked.
          offset: part ? part.offset : action === "create" ? region?.offset : undefined,
          size_mb: size ? Math.floor(Number(size)) : null, fs, label, letter, style,
          // The warning popup is the confirmation; the backend still checks for the word.
          confirm: guarded ? "protected" : "yes",
        },
      });
      setMessage("Done.");
      onDone();
    } catch (e) {
      setMessage(String(e));
    } finally {
      setBusy(false);
    }
  }

  const input = (title: string, value: string, set: (v: string) => void, hint = "") => (
    <label>{title}<input type="text" value={value} placeholder={hint} onChange={(e) => set(e.currentTarget.value)} /></label>
  );
  const select = (title: string, value: string, set: (v: string) => void, options: string[]) => (
    <label>
      {title}
      <select value={value} onChange={(e) => set(e.currentTarget.value)}>
        {options.map((o) => <option key={o} value={o}>{NAMES[o] ?? o}</option>)}
      </select>
    </label>
  );
  const target = part ? `${name(part)} (${gb(part.size)})`
    : region && action === "create" ? `unallocated space at ${gb(region.offset)} (${gb(region.size)})` : `disk ${disk.number}`;
  const guarded = isProtected(part);
  const risky = guarded || ["format", "delete", "resize", "split", "initialize", "online"].includes(action);

  return (
    <div className="card">
      <h2>Change {target} on {disk.model}</h2>
      <div className="row">
        {select("Operation", action, setAction, actions)}
        {["format", "create", "split"].includes(action) && select("File system", fs, setFs, ["NTFS", "exFAT", "FAT32"])}
        {["format", "create", "split", "label"].includes(action) && input("Label", label, setLabel)}
        {action === "letter" && input("New letter", letter, setLetter, "F")}
        {action === "create" && input("Size in MB", size, setSize,
          region ? `up to ${Math.floor(region.size / 1048576)} (all of it)` : "all free space")}
        {action === "split" && part && input("New partition size in MB", size, setSize,
          part.free != null ? `up to ${Math.floor(Math.max(0, part.free - 32 * 1048576) / 1048576)}` : "")}
        {action === "initialize" && select("Partition style", style, setStyle, ["GPT", "MBR"])}
      </div>
      {action === "resize" && part && <Resize disk={disk} part={part} value={size} onChange={setSize} />}
      <div>
        <b>Preview:</b> {NAMES[action]} on {target}, {disk.model}, {gb(disk.size)}.
        {["format", "delete"].includes(action) && " All files on it will be lost."}
        {action === "resize" && " Back up first. Power loss during a resize can destroy data."}
        {action === "online" && (disk.duplicate_of != null
          ? ` It gets a new disk ID (and its partitions new IDs), so Windows can keep it and disk ${disk.duplicate_of} online together. Partitions and files stay as they are. Something that finds this disk by its old ID, such as a boot entry, no longer will.`
          : " Its partitions and files stay as they are.")}
        {action === "split" && part && size && Number(size) > 0 &&
          ` ${name(part)} shrinks to ${gb(part.size - Number(size) * 1048576)} and a new ${fs} partition of ${gb(Number(size) * 1048576)} is made after it. Its files stay. Back up first.`}
      </div>
      {disk.slow && (
        <div>
          ⚠ This drive is answering slowly: it keeps resetting its connection. Changes still work, but each step
          can pause for a minute. Another USB port or cable, or a USB 2.0 port, often stops the resets.
        </div>
      )}
      {guarded && (
        <div>
          ⚠ This is a protected <b>{part?.type}</b> partition. Windows hides these because they hold boot files,
          recovery tools or data for another system. {action === "format"
            ? "Formatting turns it into an ordinary data partition, so it shows up in File Explorer."
            : "Deleting it frees the space for a new partition."} A computer or recovery tool that relies on it
          may stop working.
        </div>
      )}
      <div className="row">
        <button disabled={busy} onClick={() => (risky || gate.needed ? setWarn(true) : apply())}>Apply</button>
        {toPlan(action, part, { size, fs, label, letter }) && (
          <button type="button" disabled={busy} onClick={() => onPlan(toPlan(action, part, { size, fs, label, letter })!)}
            title="Queue it with other changes, preview the result and apply them together">
            Add to plan instead
          </button>
        )}
      </div>
      {warn && (
        <Popup onClose={() => setWarn(false)} close="Cancel">
          <h2>⚠ {NAMES[action]}?</h2>
          <p>
            {NAMES[action]} on <b>{target}</b>, {disk.model} ({gb(disk.size)}).{" "}
            {action === "resize" || action === "split" ? "Back up first: power loss during a resize can destroy data."
              : action === "online" ? (disk.duplicate_of != null ? `It gets a new disk ID, so it is no longer an exact copy of disk ${disk.duplicate_of}. Its files stay.` : "")
              : action === "initialize" ? "Everything on this disk will be lost."
              : action === "format" || action === "delete" ? "All files on it will be lost." : ""}
            {guarded && ` This is a protected ${part?.type} partition: a computer or recovery tool that relies on it may stop working.`}
          </p>
          {gate.view}
          <button type="button" className="danger" autoFocus={!gate.needed} disabled={!gate.ready} onClick={apply}>Proceed</button>
        </Popup>
      )}
      {message && <div>{message}</div>}
      {(busy || message === "Done.") && <Progress done={!busy} steps />}
    </div>
  );
}

export default function Partitions() {
  const [disks, setDisks] = useState<Disk[]>([]);
  // `region`: the offset is that of an unallocated region, not a partition.
  const [picked, setPicked] = useState<{ disk: number; offset: number | null; region?: boolean } | null>(null);
  const [message, setMessage] = useState("Reading disks…");
  const [menu, setMenu] = useState<Menu | null>(null);
  const [start, setStart] = useState<{ action: string; n: number }>({ action: "", n: 0 });
  const [size, setSize] = useState("");
  const [popup, setPopup] = useState(false);
  const [info, setInfo] = useState<{ title: string; text: string; busy?: boolean } | null>(null);
  const [planning, setPlanning] = useState<number | null>(null);
  const [incoming, setIncoming] = useState<Incoming | null>(null);
  const [caps, setCaps] = useState(false);

  /** Opens the planner for a disk, optionally with an operation for it. */
  const plan = (d: Disk, op?: Incoming["op"], fill = false) => {
    setPlanning(d.number);
    setPopup(false);
    setIncoming(op ? { disk: d.number, op, fill } : null);
    setTimeout(() => document.getElementById(`planner-${d.number}`)?.scrollIntoView({ behavior: "smooth", block: "start" }), 50);
  };

  useEffect(() => {
    if (!menu) return;
    const close = () => setMenu(null);
    const key = (e: KeyboardEvent) => { if (e.key === "Escape") close(); };
    window.addEventListener("click", close);
    window.addEventListener("keydown", key);
    return () => {
      window.removeEventListener("click", close);
      window.removeEventListener("keydown", key);
    };
  }, [menu]);

  const select = (diskNumber: number, offset: number | null, region = false) => {
    setPopup(false);
    if (picked?.disk !== diskNumber || picked.offset !== offset || !!picked.region !== region) setSize("");
    setPicked({ disk: diskNumber, offset, region });
  };

  function openMenu(e: React.MouseEvent, d: Disk, p?: Part, r?: Region, freed?: number) {
    e.preventDefault();
    // A menu opened from the keyboard has no pointer position.
    const box = e.currentTarget.getBoundingClientRect();
    const x = Math.min(e.clientX || box.left, window.innerWidth - 260);
    const y = Math.min(e.clientY || box.bottom, window.innerHeight - 560);
    select(d.number, p?.offset ?? r?.offset ?? null, !!r);
    setMenu({ x, y: Math.max(8, y), disk: d, part: p, region: r, freed });
  }

  const properties = (d: Disk, p: Part) => setInfo({
    title: `Properties of ${name(p)}`,
    text: [
      `Disk ${d.number}: ${d.model} (${d.style})`, `Partition number: ${p.number}`, `Type: ${p.type_name && p.type_name !== p.type ? `${p.type_name} (${p.type})` : p.type}`,
      `File system: ${p.fs || (p.detected ? `${p.detected} (Windows does not read it; it is only named here)` : "none recognised")}`, `Starts at: ${gb(p.offset)}`, `Size: ${gb(p.size)}`,
      `Free: ${p.fs && p.free != null ? gb(p.free) : "unknown"}`,
    ].join("\n"),
  });

  /** Prepares a resize to the largest size. Nothing changes until Apply and Proceed. */
  function extend(d: Disk, p: Part) {
    select(d.number, p.offset);
    setSize(String(resizeRange(p, d.partitions, d.size).max));
    setPopup(true);
    setStart((s) => ({ action: "resize", n: s.n + 1 }));
  }

  async function tool(p: Part, kind: "check" | "optimize") {
    if (kind === "optimize" && !window.confirm(
      `Optimize ${p.letter}:? This trims an SSD or defragments a hard disk. It can make deleted files on it ` +
      "unrecoverable, so do not do this if you still need to recover something.",
    )) return;
    const title = `${kind === "check" ? "File system check" : "Optimize"} of ${p.letter}:`;
    setInfo({ title, text: "Working. Do not unplug the drive.", busy: true });
    try {
      const text = await invoke<string>("partition_tool", { letter: p.letter, tool: kind });
      setInfo({ title, text: text || "Finished." });
      load();
    } catch (e) {
      setInfo({ title, text: String(e) });
    }
  }

  const load = useCallback(() => {
    invoke<Disk[]>("disk_layout")
      .then((d) => { setDisks(d); setMessage(""); })
      .catch((e) => setMessage(String(e)));
  }, []);
  useEffect(load, [load]);
  // A slow drive is shown from its last answer: keep asking until it answers again.
  const waiting = disks.some((d) => d.slow || d.responding === false);
  useEffect(() => {
    if (!waiting) return;
    const timer = setInterval(load, 5000);
    return () => clearInterval(timer);
  }, [waiting, load]);
  useEffect(() => {
    window.addEventListener("drives-changed", load);
    return () => window.removeEventListener("drives-changed", load);
  }, [load]);

  const disk = disks.find((d) => d.number === picked?.disk);
  const part = picked?.region ? undefined : disk?.partitions.find((p) => p.offset === picked?.offset);
  const region = picked?.region ? disk?.free?.find((r) => r.offset === picked.offset) : undefined;

  /** The size the selected partition is being given in the size box, or null when it is not being changed. */
  const previewMb = (d: Disk, p: Part): number | null => {
    const mine = picked?.disk === d.number && picked.offset === p.offset && !picked.region;
    if (!mine || !size || !canResize(d, p) || blocked(d, p)) return null;
    const total = Math.floor(p.size / 1048576);
    return start.action === "split" ? total - Number(size) : Number(size);
  };
  /** Bytes of this unallocated region a growing partition before it is about to take. */
  const takenBefore = (d: Disk, r: Region) => d.partitions.reduce((sum, p) => {
    const mb = previewMb(d, p);
    const touches = Math.abs(p.offset + p.size - r.offset) < 2 * 1048576;
    return mb != null && touches && mb * 1048576 > p.size ? sum + mb * 1048576 - p.size : sum;
  }, 0);

  return (
    <>
      <div className="row">
        <button onClick={load}>Reload layout</button>
        <button onClick={() => setCaps(true)}>What can be done with each file system</button>
        <small>Right-click a partition for more. Back up first.</small>
      </div>
      <OperationsRecovery onChanged={load} />
      <ExfatRollback onChanged={load} />
      {caps && <CapabilityTable onClose={() => setCaps(false)} />}
      {message && <div className="card">{message}</div>}
      {disks.map((d) => (
        <div className="card" key={d.number}>
          <h2>
            Disk {d.number}: {d.model} · {gb(d.size)} · {d.style}
            {d.system && " · Windows disk"}
            {d.readonly && " · read-only"}
            {d.style !== "RAW" && d.responding !== false && planning !== d.number && !blocked(d) && (
              <button type="button" className="plan-open" onClick={() => plan(d)}>Analyse and plan changes…</button>
            )}
          </h2>
          {d.responding === false && (
            <small>This drive is not answering, so its partitions cannot be shown. Asking again every few seconds…</small>
          )}
          {offlineWhy(d) && (
            <div className="row">
              <small>⚠ {offlineWhy(d)}</small>
              {!d.system && !d.readonly && (
                <button type="button" onClick={() => {
                  select(d.number, null);
                  setSize("");
                  setPopup(true);
                  setStart((s) => ({ action: "online", n: s.n + 1 }));
                }}>Bring the disk online…</button>
              )}
            </div>
          )}
          {d.slow && (
            <small>
              This drive is answering slowly, so this is its last known layout, including changes made here.
              It is read again every few seconds.
            </small>
          )}
          <div className="parts">
            {[
              ...d.partitions.map((p) => ({ at: p.offset, p, r: undefined as Region | undefined })),
              ...(d.free ?? []).map((r) => ({ at: r.offset, p: undefined as Part | undefined, r })),
            ].sort((a, b) => a.at - b.at).map(({ p, r }) => {
              if (r) {
                const on = picked?.disk === d.number && picked.offset === r.offset && !!picked.region;
                const left = Math.max(r.size - takenBefore(d, r), 0);
                if (left < 1048576 && left < r.size) return null;
                return (
                  <button key={`free-${r.offset}`} className={on ? "on free" : "free"}
                    style={{ flexGrow: share100(left, d.size) }}
                    title="Unallocated: click to create a partition here"
                    onClick={() => select(d.number, r.offset, true)}
                    onContextMenu={(e) => openMenu(e, d, undefined, r)}>
                    <b>Unallocated</b>
                    <small>{gb(left)}</small>
                    <small>{((left / d.size) * 100).toFixed(1)}% of disk</small>
                  </button>
                );
              }
              if (!p) return null;
              const selected = picked?.disk === d.number && picked.offset === p.offset;
              const resizable = selected && canResize(d, p) && !blocked(d, p);
              // The size box is this partition's new size, except for Split, where it is the new
              // partition's size: this one keeps the rest.
              const totalMb = Math.floor(p.size / 1048576);
              const newMb = previewMb(d, p);
              const bytes = newMb != null ? newMb * 1048576 : p.size;
              // What a shrink gives up is drawn as free space, in proportion like the rest.
              const gives = Math.max(p.size - bytes, 0);
              const used = p.fs && p.free != null && p.size > 0 ? p.size - p.free : null;
              const share = (n: number, of: number) => `${((n / of) * 100).toFixed(1)}%`;
              return (
                <Fragment key={p.offset}>
                  <button style={{ flexGrow: share100(bytes, d.size) }}
                    className={selected ? "on" : ""}
                    onClick={() => select(d.number, p.offset)}
                    onContextMenu={(e) => openMenu(e, d, p)}>
                    <b>{name(p)}</b>
                    <small>{gb(bytes)} {p.fs || p.detected}</small>
                    <small>{share(bytes, d.size)} of disk</small>
                    {used != null && <small>Used {gb(used)} ({share(used, bytes)})</small>}
                    {bytes !== p.size && <small><b>New size: {share(bytes, p.size)} of {gb(p.size)}</b></small>}
                    {used != null && (
                      <PixelBar value={(100 * Math.min(used, bytes)) / bytes} label="Used space" />
                    )}
                  </button>
                  {resizable && (
                    <Edge disk={d} part={p} value={newMb != null ? String(newMb) : ""} onChange={setSize}
                      onStart={() => {
                        // Dragging is a resize: the box then holds this partition's new size.
                        if (start.action === "split" && newMb != null) setSize(String(newMb));
                        setStart((s) => (s.action === "resize" ? s : { action: "resize", n: s.n + 1 }));
                      }} />
                  )}
                  {gives >= 1048576 && (
                    <button type="button" className="freed" style={{ flexGrow: share100(gives, d.size) }}
                      title="Click or right-click: create a partition in this space, or only shrink"
                      onClick={(e) => { e.stopPropagation(); openMenu(e, d, p, undefined, totalMb - (newMb ?? totalMb)); }}
                      onContextMenu={(e) => openMenu(e, d, p, undefined, totalMb - (newMb ?? totalMb))}>
                      <small>Free<br />{gb(gives)}<br />{share(gives, d.size)}</small>
                    </button>
                  )}
                </Fragment>
              );
            })}
            {d.style === "RAW" && (
              <button style={{ flexGrow: 1 }}
                className={picked?.disk === d.number && picked.offset === null ? "on" : ""}
                onClick={() => select(d.number, null)}
                onContextMenu={(e) => openMenu(e, d)}>
                <b>Not initialised</b>
                <small>{gb(d.size)}</small>
                <small>100% of disk</small>
              </button>
            )}
          </div>
          {planning === d.number && (
            <div id={`planner-${d.number}`}>
              <Planner disk={d.number} incoming={incoming} onIncomingUsed={() => setIncoming(null)}
                onChanged={load} onClose={() => setPlanning(null)} />
            </div>
          )}
        </div>
      ))}
      {info && (
        <Popup key={info.title} onClose={() => setInfo(null)}>
          <h2>{info.title}</h2>
          <pre>{info.text}</pre>
          {info.busy && <Progress done={false} />}
        </Popup>
      )}
      {disk && (() => {
        const form = blocked(disk, part)
          ? <div className="card">{blocked(disk, part)} It cannot be changed here.</div>
          : <Operation key={`${disk.id}:${picked?.offset}:${picked?.region}:${start.n}`} disk={disk} part={part} region={region} start={start.action} size={size} setSize={setSize}
          onDone={() => { setSize(""); load(); }} onPlan={(op) => plan(disk, op)} />;
        return popup ? <Popup onClose={() => setPopup(false)}>{form}</Popup> : form;
      })()}
      {menu && (
        <div className="menu" role="menu" style={{ left: menu.x, top: menu.y }}>
          {menu.freed != null && menu.part ? (
            <>
              <button role="menuitem" onClick={() => {
                setSize(String(menu.freed));
                setPopup(true);
                setStart((s) => ({ action: "split", n: s.n + 1 }));
              }}>
                Create partition here ({gb(menu.freed * 1048576)})…
              </button>
              <button role="menuitem" onClick={() => {
                setSize(String(Math.floor(menu.part!.size / 1048576) - menu.freed!));
                setPopup(true);
                setStart((s) => ({ action: "resize", n: s.n + 1 }));
              }}>
                Only shrink {name(menu.part)}, leave it unallocated…
              </button>
            </>
          ) : <>
          {menu.part && <button role="menuitem" onClick={() => properties(menu.disk, menu.part!)}>Properties</button>}
          {menu.part?.letter && (
            <>
              <button role="menuitem" onClick={() => tool(menu.part!, "check")}>Check file system</button>
              <button role="menuitem" onClick={() => tool(menu.part!, "optimize")}>Optimize (TRIM / defragment)…</button>
            </>
          )}
          {menu.part && (
            <>
              <button role="menuitem" disabled={!!noExtend(menu.disk, menu.part)}
                onClick={() => extend(menu.disk, menu.part!)}>
                Extend into free space…
              </button>
              {noExtend(menu.disk, menu.part) && <small>{noExtend(menu.disk, menu.part)}</small>}
            </>
          )}
          {!menu.part && menu.disk.style !== "RAW" && (
            <>
              {menu.disk.partitions.filter((p) => !noExtend(menu.disk, p)).map((p) => (
                <button key={p.offset} role="menuitem" onClick={() => extend(menu.disk, p)}>
                  Merge free space into {name(p)}…
                </button>
              ))}
              {!menu.disk.partitions.some((p) => !noExtend(menu.disk, p)) && (
                <small>No NTFS or exFAT partition sits directly before free space, so it cannot be merged.</small>
              )}
            </>
          )}
          {menu.part && menu.disk.style !== "RAW" && !menu.disk.system && (
            <button role="menuitem" onClick={() => plan(menu.disk, { op: "move", key: `p${menu.part!.offset}` }, true)}>
              Move (in the planner)…
            </button>
          )}
          {actionsFor(menu.disk, menu.part).map((a) => (
            <button key={a} role="menuitem" disabled={!!blocked(menu.disk, menu.part)}
              onClick={() => {
                // A shrink dragged on this partition: Split takes the space it frees, Resize keeps it.
                const total = menu.part ? Math.floor(menu.part.size / 1048576) : 0;
                const dragged = !menu.part || !size ? 0 : start.action === "split" ? Number(size) : total - Number(size);
                setSize(a === "split" && dragged > 0 ? String(dragged) : a === "resize" && dragged > 0 ? String(total - dragged) : "");
                setPopup(true);
                setStart((s) => ({ action: a, n: s.n + 1 }));
              }}>
              {NAMES[a]}…
            </button>
          ))}
          {blocked(menu.disk, menu.part) && <small>{blocked(menu.disk, menu.part)}</small>}
          </>}
        </div>
      )}
    </>
  );
}
