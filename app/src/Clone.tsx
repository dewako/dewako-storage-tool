import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { AdminButton } from "./Imaging";
import { unsuitable, type Disk } from "./cloneTarget";

type Drive = { id: number; name: string; size: number };
type Progress = {
  running: boolean; phase: string; source: number; target: number; done: number; total: number;
  bad_bytes: number; mismatched: number; message: string;
};

const gb = (b: number) => `${(b / 1e9).toFixed(1)} GB`;

export function CloneDrive({ drive }: { drive: Drive }) {
  const [disks, setDisks] = useState<Disk[]>([]);
  const [target, setTarget] = useState("");
  const [confirm, setConfirm] = useState("");
  const [newId, setNewId] = useState(true);
  const [verify, setVerify] = useState(true);
  const [progress, setProgress] = useState<Progress | null>(null);
  const [message, setMessage] = useState("");

  const [loading, setLoading] = useState(false);
  const load = () => {
    setMessage("");
    setLoading(true);
    invoke<Disk[]>("fast_disks")
      .then(setDisks)
      .catch((e) => setMessage(String(e)))
      .finally(() => setLoading(false));
  };
  useEffect(load, []);
  useEffect(() => {
    const poll = () => invoke<Progress | null>("clone_status").then(setProgress).catch(console.error);
    poll();
    const timer = setInterval(poll, 1000);
    return () => clearInterval(timer);
  }, []);

  const source = disks.find((d) => d.number === drive.id);
  const chosen = disks.find((d) => String(d.number) === target);
  const ready = chosen && !unsuitable(source, chosen) && confirm.trim().toUpperCase() === "ERASE";

  async function start() {
    if (!chosen) return;
    setMessage("Checking…");
    try {
      await invoke("start_clone", {
        source: drive.id, target: chosen.number, targetId: chosen.id, confirm, newId, verify,
      });
      setMessage("");
      setConfirm("");
    } catch (e) {
      setMessage(String(e));
    }
  }
  const percent = progress?.total ? (progress.done / progress.total) * 100 : 0;

  return (
    <>
      <div className="card">
        <h2>Clone {drive.name} ({gb(drive.size)}) to another drive</h2>
        <small>
          Copies every sector, partitions and boot code included, onto another disk. <b>Everything on the target
          is erased.</b> The target must be at least as large. Extra space is left unallocated; extend a partition
          afterwards in the Partitions tab. Unreadable source blocks become zeros. Both disks are taken offline
          while copying, so their drive letters disappear until it finishes; close any files open on them first.
        </small>
        {source?.system && (
          <div>
            ⚠ Windows is running from this drive. Files change while it is copied, so the copy may be inconsistent.
            Close other programs first.
          </div>
        )}
        <div className="row">
          <label>
            Target drive
            <select value={target} onChange={(e) => { setTarget(e.currentTarget.value); setConfirm(""); }}>
              <option value="">Choose…</option>
              {disks.filter((d) => d.number !== drive.id).map((d) => {
                const why = unsuitable(source, d);
                return (
                  <option key={d.number} value={d.number} disabled={!!why}>
                    {d.responding === false
                      ? `Disk ${d.number} — Not responding`
                      : `Disk ${d.number}: ${d.model} (${gb(d.size)})${d.letters?.length ? ` ${d.letters.join(" ")}` : ""}${why && ` — ${why}`}`}
                  </option>
                );
              })}
            </select>
          </label>
          <button onClick={load} disabled={loading}>{loading ? "Reading…" : "Refresh"}</button>
        </div>
        <label>
          <input type="checkbox" checked={newId} onChange={(e) => setNewId(e.currentTarget.checked)} />
          Give the copy a new disk ID, so Windows can use both disks at once. Turn this off only if you will boot
          from the copy with the original removed.
        </label>
        <label>
          <input type="checkbox" checked={verify} onChange={(e) => setVerify(e.currentTarget.checked)} />
          Verify afterwards by reading both disks again (takes about as long as the copy).
        </label>
        {chosen && !unsuitable(source, chosen) && (
          <div className="row">
            <label>
              Type ERASE to wipe Disk {chosen.number} ({chosen.model})
              <input type="text" value={confirm} onChange={(e) => setConfirm(e.currentTarget.value)} />
            </label>
            <button disabled={!ready || progress?.running} onClick={start}>Start clone</button>
          </div>
        )}
        {message && <div>{message}</div>}
        <AdminButton />
      </div>
      {progress && (
        <div className="card">
          <h2>{progress.running ? progress.phase : "Last clone"}: Disk {progress.source} → Disk {progress.target}</h2>
          <div>{gb(progress.done)} of {gb(progress.total)} ({percent.toFixed(1)}%)</div>
          <div className="bar"><i style={{ width: `${percent}%`, background: "var(--series)" }} /></div>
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
    </>
  );
}
