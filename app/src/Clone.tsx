import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { AdminButton } from "./Imaging";
import { FolderField } from "./Recovery";
import { CloneFlow } from "./CloneFlow";
import { Warning, clock, useElapsed } from "./backupShared";
import { currentSettings } from "./settings";
import { sized } from "./units";
import { setBusy } from "./busy";
import { partitionUnsuitable, unsuitable, type Disk, type Part } from "./cloneTarget";

type Drive = { id: number; name: string; size: number };
type Progress = {
  running: boolean; title: string; phase: string; done: number; total: number;
  bad_bytes: number; mismatched: number; message: string;
  mode: string; source_size: number; target_size: number; sector: number; written: number;
  /** Bytes a second, measured by the engine: over the last few seconds, and on average this phase. */
  speed: number; average: number; elapsed_ms: number;
  /** How the disks are being read and written. */
  io: string;
};
type IoChoice = "auto" | "threads" | "overlapped";
type Journal = { title: string; mode: string; started: number; updated: number; done: number; total: number };
type CloneMode = "smart" | "exact" | "update";
const MODES: Record<CloneMode, string> = {
  smart: "Smart: copy only used space",
  exact: "Exact: every sector, same disk IDs",
  update: "Update an earlier clone: write only what changed",
};
const rate = (b: number) => `${(b / 1e6).toFixed(b >= 1e8 ? 0 : 1)} MB/s`;
type ImageProgress = {
  running: boolean; source: number; done: number; total: number; bad_bytes: number; output: string; message: string;
};
type Mode = "disk" | "partition" | "image";

const gb = (b: number) => sized(b, () => (b >= 1e9 ? `${(b / 1e9).toFixed(1)} GB` : `${Math.round(b / 1048576)} MB`));
const letters = (d: Disk) => (d.partitions ?? []).filter((p) => p.letter).map((p) => `${p.letter}:`).join(" ");
const diskName = (d: Disk) =>
  `Disk ${d.number}: ${d.model} (${gb(d.size)}, ${d.sector}-byte sectors)${letters(d) ? ` ${letters(d)}` : ""}${d.slow ? " — slow" : ""}`;
const partName = (p: Part) =>
  `${p.letter ? `${p.letter}: ` : ""}${p.label || p.type}${p.fs ? ` · ${p.fs}` : ""} · ${gb(p.size)}`;
/** A partition is chosen as "disk:offset", which stays the same while numbers can shift. */
const key = (d: Disk, p: Part) => `${d.number}:${p.offset}`;

const SLOW_WARNING =
  "⚠ This drive is answering slowly and was listed from its last answer. If it keeps resetting, a clone onto it " +
  "can be very slow or stop partway. Try another cable or USB port first.";

export function CloneDrive({ drive }: { drive: Drive }) {
  const [mode, setMode] = useState<Mode>("disk");
  const [folder, setFolder] = useState("");
  const [image, setImage] = useState<ImageProgress | null>(null);
  const [disks, setDisks] = useState<Disk[]>([]);
  const [target, setTarget] = useState("");
  const [sourcePart, setSourcePart] = useState("");
  const [warn, setWarn] = useState(false);
  const [newId, setNewId] = useState(true);
  const [verify, setVerify] = useState(() => currentSettings().verifyClone);
  const [cloneMode, setCloneMode] = useState<CloneMode>("smart");
  const [table, setTable] = useState("keep");
  const [grow, setGrow] = useState(false);
  const [io, setIo] = useState<IoChoice>("auto");
  const [interrupted, setInterrupted] = useState<Journal | null>(null);
  const [progress, setProgress] = useState<Progress | null>(null);
  const [message, setMessage] = useState("");
  const [loading, setLoading] = useState(false);

  const load = () => {
    setLoading(true);
    invoke<Disk[]>("disk_layout")
      .then((list) => { setDisks(list); setMessage(""); })
      .catch((e) => setMessage(String(e)))
      .finally(() => setLoading(false));
  };
  useEffect(load, []);
  useEffect(() => {
    invoke<Journal | null>("clone_interrupted").then(setInterrupted).catch(() => {});
    // The window will not close while a clone writes; say why.
    const stop = listen("clone-blocks-close", () =>
      alert("A clone is still writing to the target. Cancel it first, or wait until it finishes."));
    return () => { stop.then((f) => f()); };
  }, []);
  // A drive that did not answer may answer later: ask again every few seconds.
  const waiting = disks.some((d) => d.responding === false);
  useEffect(() => {
    if (!waiting) return;
    const timer = setInterval(load, 5000);
    return () => clearInterval(timer);
  }, [waiting]);
  useEffect(() => {
    const poll = () => {
      invoke<Progress | null>("clone_status").then(setProgress).catch(console.error);
      invoke<ImageProgress | null>("image_status").then(setImage).catch(console.error);
    };
    poll();
    const timer = setInterval(poll, 1000);
    return () => clearInterval(timer);
  }, []);

  const source = disks.find((d) => d.number === drive.id);
  const others = disks.filter((d) => d.number !== drive.id);
  const fromPart = source?.partitions?.find((p) => key(source, p) === sourcePart);

  // Whole drive
  const chosenDisk = disks.find((d) => String(d.number) === target);
  // One partition
  const targets = disks.flatMap((d) => (d.partitions ?? []).map((p) => ({ disk: d, part: p })));
  const chosenPart = targets.find((t) => key(t.disk, t.part) === target);

  const problem = mode === "disk"
    ? (chosenDisk ? unsuitable(source, chosenDisk, cloneMode) : "Choose a target.")
    : (chosenPart ? partitionUnsuitable(source, fromPart, chosenPart.disk, chosenPart.part) : "Choose a target.");
  const targetText = mode === "disk"
    ? chosenDisk && `Disk ${chosenDisk.number} (${chosenDisk.model})`
    : chosenPart && `${partName(chosenPart.part)} on Disk ${chosenPart.disk.number}`;
  const targetDisk = mode === "disk" ? chosenDisk : chosenPart?.disk;

  /** What the warning lists as lost: the partitions on the target. */
  const lost = (mode === "disk" ? chosenDisk?.partitions ?? [] : chosenPart ? [chosenPart.part] : []).map(partName);

  function switchMode(next: Mode) {
    setMode(next);
    if (next === "partition" && cloneMode === "update") setCloneMode("smart");
    setTarget("");
    setWarn(false);
  }

  async function start() {
    setWarn(false);
    setMessage("Checking…");
    // The warning popup is the confirmation; the engine still checks for the word.
    const confirm = "ERASE";
    try {
      if (mode === "image") {
        await invoke("start_image", { source: drive.id, folder: folder.trim() });
      } else if (mode === "disk" && chosenDisk) {
        await invoke("start_clone", {
          source: drive.id, target: chosenDisk.number, targetId: chosenDisk.id, confirm, newId, verify,
          mode: cloneMode, table: cloneMode === "smart" ? table : "keep", grow: cloneMode !== "exact" && grow, io,
        });
      } else if (mode === "partition" && chosenPart && fromPart) {
        await invoke("start_partition_clone", {
          request: {
            source: drive.id, source_partition: fromPart.number, source_offset: fromPart.offset,
            target: chosenPart.disk.number, target_id: chosenPart.disk.id,
            target_partition: chosenPart.part.number, target_offset: chosenPart.part.offset, confirm, verify,
            mode: cloneMode === "exact" ? "exact" : "smart", io,
          },
        });
      }
      setMessage("");
    } catch (e) {
      setMessage(String(e));
    }
  }
  const percent = progress?.total ? (progress.done / progress.total) * 100 : 0;
  const imagePercent = image?.total ? (image.done / image.total) * 100 : 0;
  const imageSeconds = useElapsed(!!image?.running);
  const [fromText, toText] = (progress?.title ?? "").split(" → ");
  const busy = !!(progress?.running || image?.running);
  useEffect(() => {
    setBusy("clone", busy);
    return () => setBusy("clone", false);
  }, [busy]);
  const nameOf = (n: number) => disks.find((d) => d.number === n)?.model ?? "";

  return (
    <>
      <div className="card">
        <h2>Clone {drive.name} ({gb(drive.size)})</h2>
        {source && <small>Source: {source.sector}-byte sectors, {source.partitions?.length ?? 0} partitions.</small>}
        <div className="switch" role="group" aria-label="What to clone">
          {([["disk", "Whole drive"], ["partition", "One partition"], ["image", "Image file"]] as const).map(([m, text]) => (
            <button key={m} className={mode === m ? "on" : ""} aria-pressed={mode === m}
              onClick={() => { if (mode !== m) switchMode(m); }}>{text}</button>
          ))}
        </div>
        {interrupted && !progress?.running && (
          <div>
            ⚠ The clone {interrupted.title} ({interrupted.mode}) stopped at{" "}
            {interrupted.total ? ((interrupted.done / interrupted.total) * 100).toFixed(0) : 0}% on{" "}
            {new Date(interrupted.updated * 1000).toLocaleString()}: the app or computer closed while it ran, so that
            target is incomplete. Start it again; <b>Update</b> copies only what is still missing.
          </div>
        )}
        {mode !== "image" && (
          <div className="row">
            <label>
              How to copy
              <select value={cloneMode} onChange={(e) => { setCloneMode(e.currentTarget.value as CloneMode); setTarget(""); }}>
                {(mode === "disk" ? ["smart", "exact", "update"] : ["smart", "exact"]).map((m) => (
                  <option key={m} value={m}>{MODES[m as CloneMode]}</option>
                ))}
              </select>
            </label>
            <small>
              {cloneMode === "smart" && "NTFS, exFAT, FAT32, FAT16 and FAT12 are copied by their used space; other file systems and partition tables sector by sector. The target only needs room for the partitions."}
              {cloneMode === "exact" && "Every sector, unused space included, and the same disk and partition IDs. Windows keeps one of two identical disks offline while both are connected."}
              {cloneMode === "update" && "For a disk cloned here before: both disks are read at once and only pieces that differ are written. Every piece is compared, so nothing is assumed about the target."}
            </small>
          </div>
        )}
        {mode === "image" ? (
          <>
            <small>
              Copies the whole drive, unused space included, into one file. The destination needs at least the
              drive's full size and must be on a different physical drive. Unreadable blocks become zeros.
            </small>
            <div className="row">
              <FolderField title="Save the image to" value={folder} onChange={setFolder} />
              <button disabled={!folder.trim() || busy} onClick={start}>Create image</button>
            </div>
          </>
        ) : mode === "disk" ? (
          <small>
            Copies every sector, partitions and boot code included, onto another disk. <b>Everything on the target
            is erased.</b> The target must be at least as large and use the same sector size, because the partition
            table counts in sectors. Extra space is left unallocated; extend a partition afterwards in the Partitions
            tab. Both disks are taken offline while copying, so their drive letters disappear until it finishes.
          </small>
        ) : (
          <small>
            Copies one partition, sector by sector, over a partition of the same size or larger. <b>Everything in
            the target partition is erased</b>; the rest of that disk is untouched. The target drive's sectors must be
            the same size as the source's or smaller, or the copied file system will not open. The source is locked
            during the copy, so close files open on it first.
          </small>
        )}
        {source?.system && mode !== "image" && (mode === "disk" || fromPart?.locked) && (
          <div>
            ⚠ Windows is running from this {mode === "disk" ? "drive" : "partition"}. Files change while it is copied,
            so the copy may be inconsistent. Close other programs first.
          </div>
        )}
        {mode !== "image" && <>
        {mode === "partition" && (
          <label>
            Source partition
            <select value={sourcePart} onChange={(e) => { setSourcePart(e.currentTarget.value); setTarget(""); }}>
              <option value="">Choose…</option>
              {source?.partitions?.map((p) => (
                <option key={key(source, p)} value={key(source, p)}>Partition {p.number}: {partName(p)}</option>
              ))}
            </select>
          </label>
        )}
        <div className="row">
          <label>
            {mode === "disk" ? "Target drive" : "Target partition"}
            <select value={target} onChange={(e) => { setTarget(e.currentTarget.value); }}>
              <option value="">Choose…</option>
              {mode === "disk"
                ? others.map((d) => {
                  const why = unsuitable(source, d, cloneMode);
                  return (
                    <option key={d.number} value={d.number} disabled={!!why}>
                      {d.responding === false ? `Disk ${d.number} — Not responding, asking again…` : `${diskName(d)}${why && ` — ${why}`}`}
                    </option>
                  );
                })
                : disks.map((d) => (
                  <optgroup key={d.number} label={d.responding === false ? `Disk ${d.number} — Not responding, asking again…` : diskName(d)}>
                    {(d.partitions ?? []).map((p) => {
                      const why = partitionUnsuitable(source, fromPart, d, p);
                      return (
                        <option key={key(d, p)} value={key(d, p)} disabled={!!why}>
                          Partition {p.number}: {partName(p)}{why && ` — ${why}`}
                        </option>
                      );
                    })}
                  </optgroup>
                ))}
            </select>
          </label>
          <button onClick={load} disabled={loading}>{loading ? "Reading…" : "Refresh"}</button>
        </div>
        {targetDisk?.slow && <div>{SLOW_WARNING}</div>}
        {mode === "disk" && cloneMode === "smart" && (
          <label>
            Partition table on the copy
            <select value={table} onChange={(e) => setTable(e.currentTarget.value)}>
              <option value="keep">Same as the source</option>
              <option value="gpt">Convert to GPT</option>
              <option value="mbr">Convert to MBR (4 partitions, 2 TB at most)</option>
            </select>
          </label>
        )}
        {mode === "disk" && cloneMode === "smart" && table !== "keep" && (
          <small>
            Partitions stay where they are; only the table and the IDs are new. Boot files are not converted: a copied
            Windows system disk will not start after a conversion. Use Windows' mbr2gpt for that.
            {table === "mbr" &&
              " In testing, Windows often left a copy converted to MBR with its volumes hidden, so its files could not be opened. The copy itself was always complete."}
          </small>
        )}
        {mode === "disk" && cloneMode !== "exact" && (
          <label>
            <input type="checkbox" checked={grow} onChange={(e) => setGrow(e.currentTarget.checked)} />
            Afterwards, grow the last partition into the target's extra space (NTFS only).
          </label>
        )}
        {mode === "disk" && cloneMode === "smart" && table === "keep" && (
          <label>
            <input type="checkbox" checked={newId} onChange={(e) => setNewId(e.currentTarget.checked)} />
            Give the copy a new disk ID, so Windows can use both disks at once. Turn this off only if you will boot
            from the copy with the original removed.
          </label>
        )}
        <label>
          Disk I/O
          <select value={io} onChange={(e) => setIo(e.currentTarget.value as IoChoice)}>
            <option value="auto">Automatic: measure, then use the faster</option>
            <option value="threads">Threads: one read ahead of the write</option>
            <option value="overlapped">Overlapped: several requests in flight</option>
          </select>
        </label>
        {io === "auto" && (
          <small>
            Copies over 2 GB try each way on their first part, with real copying, and finish with the fastest.
            Smaller copies use threads.
          </small>
        )}
        <label>
          <input type="checkbox" checked={verify} onChange={(e) => setVerify(e.currentTarget.checked)} />
          Verify afterwards: the target is read back and checked against BLAKE3 hashes taken while copying.
        </label>
        {targetText && !problem && (
          <div className="row">
            <button disabled={busy} onClick={() => setWarn(true)}>Start clone…</button>
          </div>
        )}
        {warn && targetText && !problem && (
          <Warning title={`Erase ${targetText}?`} proceed="Erase it and clone" onProceed={start} onCancel={() => setWarn(false)}>
            <p>
              <b>Everything on {targetText} will be replaced</b> with a copy of {drive.name}. This cannot be undone.
            </p>
            {!!lost.length && (
              <>
                <p>This will be lost:</p>
                <ul className="issues">{lost.map((l) => <li key={l} className="sev-error">{l}</li>)}</ul>
              </>
            )}
          </Warning>
        )}
        </>}
        {message && <div>{message}</div>}
        <AdminButton />
      </div>
      {progress && (
        <div className="card">
          <h2>{progress.running ? progress.phase : "Last clone"}: {progress.title}</h2>
          <CloneFlow
            source={{ label: fromText || "Source", detail: "reading" }}
            target={{ label: toText || "Target", detail: progress.phase === "Verifying" ? "comparing" : "writing" }}
            percent={percent} running={progress.running} phase={progress.phase} />
          <div>{gb(progress.done)} of {gb(progress.total)} ({percent.toFixed(1)}%), {gb(Math.max(0, progress.total - progress.done))} to go</div>
          {progress.elapsed_ms > 0 && (
            <div>
              {progress.running && <>Now {rate(progress.speed)} · </>}average {rate(progress.average)} · {clock(progress.elapsed_ms / 1000)} so far
              {progress.running && (progress.speed || progress.average) > 0 &&
                ` · about ${clock((progress.total - progress.done) / (progress.speed || progress.average))} left in this step`}
            </div>
          )}
          <small>
            Mode: {MODES[progress.mode as CloneMode] ?? progress.mode}. Source {gb(progress.source_size)}, target{" "}
            {gb(progress.target_size)}{progress.sector ? `, ${progress.sector}-byte sectors` : ""}.
            {progress.mode === "update" && ` Written so far: ${gb(progress.written)}.`}
            {progress.io && ` Disk I/O: ${progress.io}.`}
          </small>
          <div>Unreadable: {progress.bad_bytes.toLocaleString()} bytes</div>
          {progress.phase === "Verifying" || !progress.running ? <div>Differences found: {progress.mismatched.toLocaleString()} bytes</div> : null}
          {progress.message && <div>{progress.message}</div>}
          {progress.running && (
            <div className="row">
              <button onClick={() => invoke("cancel_clone")}>Cancel</button>
              <small>Keep the app open until it finishes. A cancelled copy leaves the target unusable until a clone or Update finishes.</small>
            </div>
          )}
        </div>
      )}
      {image && (
        <div className="card">
          <h2>{image.running ? "Making an image" : "Last image"}: Disk {image.source} → file</h2>
          <CloneFlow
            source={{ label: `Disk ${image.source}`, detail: nameOf(image.source) || "reading" }}
            target={{ label: image.output.split("\\").pop() || "Image file", detail: "image file" }}
            percent={imagePercent} running={image.running} phase="Copying" />
          <div>
            {gb(image.done)} of {gb(image.total)} ({imagePercent.toFixed(1)}%)
            {image.running && ` · ${clock(imageSeconds)} so far`}
            {image.running && imageSeconds > 5 && image.done > 0 && image.total > image.done &&
              ` · about ${clock((imageSeconds * (image.total - image.done)) / image.done)} left`}
          </div>
          <div>Unreadable: {image.bad_bytes.toLocaleString()} bytes</div>
          <small>{image.output}</small>
          {image.message && <div>{image.message}</div>}
          {image.running && (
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
