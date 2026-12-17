import PixelBar from "./PixelBar";
import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import { AdminButton } from "./Imaging";
import Undelete from "./Undelete";

const GROUPS: [string, [string, string][]][] = [
  ["Photos", [["jpg", "JPEG"], ["png", "PNG"], ["gif", "GIF"], ["bmp", "BMP"], ["tif", "TIFF, CR2, NEF, DNG"],
    ["psd", "Photoshop"], ["raf", "Fuji RAW"], ["orf", "Olympus RAW"], ["rw2", "Panasonic RAW"],
    ["x3f", "Sigma RAW"], ["crw", "Canon CRW"]]],
  ["Video", [["mov", "MP4, MOV"], ["mkv", "MKV, WebM"], ["riff", "AVI, WAV"], ["mpg", "MPEG"], ["flv", "FLV"],
    ["asf", "WMV, WMA"]]],
  ["Audio", [["mp3", "MP3"], ["flac", "FLAC"], ["ogg", "OGG"]]],
  ["Documents", [["doc", "Word, Excel, PowerPoint (old)"], ["zip", "DOCX, XLSX, ZIP"], ["pdf", "PDF"],
    ["txt", "Text, RTF, HTML"]]],
  ["Archives", [["rar", "RAR"], ["7z", "7-Zip"], ["gz", "GZip"], ["tar", "TAR"]]],
  ["Email and data", [["pst", "Outlook"], ["sqlite", "SQLite"]]],
];

/** A destination path that can be browsed for or typed. */
export function FolderField({ title, value, onChange }: {
  title: string; value: string; onChange: (folder: string) => void;
}) {
  const [error, setError] = useState("");
  async function browse() {
    try {
      const picked = await open({ directory: true, title });
      if (picked) onChange(picked);
    } catch (e) {
      setError(String(e));
    }
  }
  return (
    <>
      <label className="grow">
        {title}
        <input type="text" value={value} placeholder="No folder chosen yet"
          onChange={(e) => onChange(e.currentTarget.value)} />
      </label>
      <button type="button" onClick={browse}>Choose folder…</button>
      {error && <small>{error}</small>}
    </>
  );
}

type ScanStatus = {
  running: boolean; seconds: number; message: string; folder: string; log: string[];
  found: { files: number; bytes: number; by_type: Record<string, number>; recent: string[] };
};

const clock = (s: number) => new Date(s * 1000).toISOString().slice(11, 19);

/** What the hidden PhotoRec scan is doing. */
function ScanActivity() {
  const [status, setStatus] = useState<ScanStatus | null>(null);
  const [error, setError] = useState("");
  useEffect(() => {
    let waiting = false;
    const poll = () => {
      if (waiting) return; // a large result folder can take longer than one tick
      waiting = true;
      invoke<ScanStatus | null>("scan_status").then(setStatus)
        .catch((e) => setError(String(e))).finally(() => { waiting = false; });
    };
    poll();
    const timer = setInterval(poll, 2000);
    return () => clearInterval(timer);
  }, []);
  if (!status) return null;
  const { found } = status;

  return (
    <div className="card">
      <h2>Deep scan activity</h2>
      <div>
        <b>{status.message}</b> {clock(status.seconds)} · {found.files.toLocaleString()} files ·{" "}
        {(found.bytes / 1e9).toFixed(2)} GB
      </div>
      {status.running && <PixelBar task live value={null} label="Deep scan" />}
      <small>{status.folder}</small>
      <div className="row">
        <button disabled={!status.running} onClick={() => invoke("stop_scan")}>Stop scan</button>
        <button onClick={() => invoke("open_scan_folder").catch((e) => setError(String(e)))}>Open folder</button>
      </div>
      {error && <div>{error}</div>}
      {found.files > 0 && (
        <>
          <div className="row">
            {Object.entries(found.by_type).map(([type, n]) => <span key={type}><b>{type}</b> {n}</span>)}
          </div>
          <h2>Latest files</h2>
          <pre>{found.recent.join("\n")}</pre>
        </>
      )}
      {status.log.length > 0 && (
        <>
          <h2>Log</h2>
          <pre>{status.log.join("\n")}</pre>
        </>
      )}
    </div>
  );
}

type Props = { drive: { id: number; name: string; media: string; volumes: { letter: string; fs?: string }[] } };

export default function Recovery({ drive }: Props) {
  const [folder, setFolder] = useState("");
  const [types, setTypes] = useState<string[]>([]);
  const [everything, setEverything] = useState(false);
  const [message, setMessage] = useState("");
  const [starting, setStarting] = useState(false);
  const letters = drive.volumes.map((v) => v.letter).join(", ") || "no lettered volumes";
  const ready = folder.trim() !== "" && !starting;

  const toggle = (ids: string[], on: boolean) =>
    setTypes((now) => (on ? [...new Set([...now, ...ids])] : now.filter((t) => !ids.includes(t))));

  async function start(method: "photorec" | "testdisk") {
    if (method === "testdisk" && !window.confirm(
      "TestDisk can write to drives. Choosing 'Write' for a partition table or boot sector changes the " +
      "drive and can lose data. To only get files back, use its undelete and copy options. Open TestDisk?",
    )) return;
    setStarting(true);
    setMessage("Starting…");
    try {
      const output = await invoke<string>("start_recovery", {
        method, source: drive.id, folder: folder.trim(), types: everything ? [] : types,
      });
      setMessage(method === "photorec"
        ? "Scan started. Progress is shown below."
        : `TestDisk opened in its own window. Results folder: ${output}`);
    } catch (e) {
      setMessage(String(e));
    } finally {
      setStarting(false);
    }
  }

  return (
    <>
      <div className="card">
        <h2>Recover from: {drive.name} ({letters})</h2>
        <small>Stop using this drive until recovery is finished. Pick the source in the list on the left.</small>
        {drive.media === "SSD" && (
          <div>! This is an SSD. Deleted files are often erased by TRIM and may not be recoverable.</div>
        )}
        <div className="row">
          <FolderField title="Save recovered data to (a different physical drive)" value={folder} onChange={setFolder} />
        </div>
        {message && <div>{message}</div>}
        <AdminButton />
      </div>

      <Undelete key={drive.id} source={drive.id} volumes={drive.volumes} folder={folder} />

      <ScanActivity />

      <div className="card">
        <h2>Deep scan by file type (PhotoRec)</h2>
        <small>Searches the whole drive. File names and folders are usually lost.</small>
        <label className="check">
          <input type="checkbox" checked={everything} onChange={(e) => setEverything(e.currentTarget.checked)} />
          Every file type PhotoRec knows
        </label>
        {!everything && GROUPS.map(([group, items]) => {
          const ids = items.map(([id]) => id);
          return (
            <div className="row" key={group}>
              <label className="check group">
                <input type="checkbox" checked={ids.every((id) => types.includes(id))}
                  onChange={(e) => toggle(ids, e.currentTarget.checked)} />
                <b>{group}</b>
              </label>
              {items.map(([id, name]) => (
                <label className="check" key={id}>
                  <input type="checkbox" checked={types.includes(id)}
                    onChange={(e) => toggle([id], e.currentTarget.checked)} />
                  {name}
                </label>
              ))}
            </div>
          );
        })}
        <button disabled={!ready || (!everything && !types.length)} onClick={() => start("photorec")}>
          Start deep scan
        </button>
        {!folder.trim() && <div><b>! Choose where to save first. The recovery buttons stay off until you do.</b></div>}
        {!everything && !types.length && <small>Tick at least one file type to enable the deep scan.</small>}
      </div>

      <div className="card">
        <h2>Undelete and lost partitions (TestDisk)</h2>
        <small>
          Can restore deleted files with their names on NTFS, FAT and exFAT, and find lost partitions.
          It runs in its own text window.
        </small>
        <div className="row">
          <button disabled={!ready} onClick={() => start("testdisk")}>Open TestDisk</button>
        </div>
      </div>

      <small>
        PhotoRec and TestDisk 7.2 by CGSecurity (cgsecurity.org), GNU GPL. Licence: tools\testdisk\testdisk-7.2\COPYING.txt
      </small>
    </>
  );
}
