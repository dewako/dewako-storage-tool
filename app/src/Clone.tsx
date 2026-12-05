import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { AdminButton } from "./Imaging";
import { FolderField } from "./Recovery";
import { CloneFlow } from "./CloneFlow";
import { partitionUnsuitable, unsuitable, type Disk, type Part } from "./cloneTarget";

type Drive = { id: number; name: string; size: number };
type Progress = {
  running: boolean; title: string; phase: string; done: number; total: number;
  bad_bytes: number; mismatched: number; message: string;
};
type ImageProgress = {
  running: boolean; source: number; done: number; total: number; bad_bytes: number; output: string; message: string;
};
type Mode = "disk" | "partition" | "image";

const gb = (b: number) => (b >= 1e9 ? `${(b / 1e9).toFixed(1)} GB` : `${Math.round(b / 1048576)} MB`);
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
  const [confirm, setConfirm] = useState("");
  const [newId, setNewId] = useState(true);
  const [verify, setVerify] = useState(true);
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
    ? (chosenDisk ? unsuitable(source, chosenDisk) : "Choose a target.")
    : (chosenPart ? partitionUnsuitable(source, fromPart, chosenPart.disk, chosenPart.part) : "Choose a target.");
  const targetText = mode === "disk"
    ? chosenDisk && `Disk ${chosenDisk.number} (${chosenDisk.model})`
    : chosenPart && `${partName(chosenPart.part)} on Disk ${chosenPart.disk.number}`;
  const targetDisk = mode === "disk" ? chosenDisk : chosenPart?.disk;
  const ready = !problem && confirm.trim().toUpperCase() === "ERASE";

  function switchMode(next: Mode) {
    setMode(next);
    setTarget("");
    setConfirm("");
  }

  async function start() {
    setMessage("Checking…");
    try {
      if (mode === "image") {
        await invoke("start_image", { source: drive.id, folder: folder.trim() });
      } else if (mode === "disk" && chosenDisk) {
        await invoke("start_clone", {
          source: drive.id, target: chosenDisk.number, targetId: chosenDisk.id, confirm, newId, verify,
        });
      } else if (mode === "partition" && chosenPart && fromPart) {
        await invoke("start_partition_clone", {
          request: {
            source: drive.id, source_partition: fromPart.number, source_offset: fromPart.offset,
            target: chosenPart.disk.number, target_id: chosenPart.disk.id,
            target_partition: chosenPart.part.number, target_offset: chosenPart.part.offset, confirm, verify,
          },
        });
      }
      setMessage("");
      setConfirm("");
    } catch (e) {
      setMessage(String(e));
    }
  }
  const percent = progress?.total ? (progress.done / progress.total) * 100 : 0;
  const imagePercent = image?.total ? (image.done / image.total) * 100 : 0;
  const [fromText, toText] = (progress?.title ?? "").split(" → ");
  const busy = !!(progress?.running || image?.running);
  const nameOf = (n: number) => disks.find((d) => d.number === n)?.model ?? "";

  return (
    <>
      <div className="card">
        <h2>Clone {drive.name} ({gb(drive.size)})</h2>
        {source && <small>Source: {source.sector}-byte sectors, {source.partitions?.length ?? 0} partitions.</small>}
        <div className="row" role="radiogroup" aria-label="What to clone">
          <label><input type="radio" checked={mode === "disk"} onChange={() => switchMode("disk")} /> Whole drive</label>
          <label><input type="radio" checked={mode === "partition"} onChange={() => switchMode("partition")} /> One partition</label>
          <label><input type="radio" checked={mode === "image"} onChange={() => switchMode("image")} /> Image file</label>
        </div>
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
            <select value={sourcePart} onChange={(e) => { setSourcePart(e.currentTarget.value); setTarget(""); setConfirm(""); }}>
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
            <select value={target} onChange={(e) => { setTarget(e.currentTarget.value); setConfirm(""); }}>
              <option value="">Choose…</option>
              {mode === "disk"
                ? others.map((d) => {
                  const why = unsuitable(source, d);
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
        {mode === "disk" && (
          <label>
            <input type="checkbox" checked={newId} onChange={(e) => setNewId(e.currentTarget.checked)} />
            Give the copy a new disk ID, so Windows can use both disks at once. Turn this off only if you will boot
            from the copy with the original removed.
          </label>
        )}
        <label>
          <input type="checkbox" checked={verify} onChange={(e) => setVerify(e.currentTarget.checked)} />
          Verify afterwards by reading both again (takes about as long as the copy).
        </label>
        {targetText && !problem && (
          <div className="row">
            <label>
              Type ERASE to wipe {targetText}
              <input type="text" value={confirm} onChange={(e) => setConfirm(e.currentTarget.value)} />
            </label>
            <button disabled={!ready || busy} onClick={start}>Start clone</button>
          </div>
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
          <div>{gb(progress.done)} of {gb(progress.total)} ({percent.toFixed(1)}%)</div>
          <div>Unreadable: {progress.bad_bytes.toLocaleString()} bytes</div>
          {progress.phase !== "Copying" && <div>Differences found: {progress.mismatched.toLocaleString()} bytes</div>}
          {progress.message && <div>{progress.message}</div>}
          {progress.running && (
            <div className="row">
              <button onClick={() => invoke("cancel_clone")}>Cancel</button>
              <small>Keep the app open until it finishes. A cancelled copy leaves the target unusable.</small>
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
          <div>{gb(image.done)} of {gb(image.total)} ({imagePercent.toFixed(1)}%)</div>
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
