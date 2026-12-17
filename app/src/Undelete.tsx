import { useMemo, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { FolderField } from "./Recovery";

type Deleted = { id: number; folder: string; name: string; size: number; condition: string };
type Scanned = { files: Deleted[]; warnings: string[] };
type Restored = { folder: string; saved: number; failed: string[] };
type Node = { name: string; folders: Map<string, Node>; files: Deleted[]; ids: number[] };

/** File name endings and the PhotoRec family that finds them. */
const FAMILIES: Record<string, string> = {
  jpg: "jpg", jpeg: "jpg", gif: "gif", png: "png", bmp: "bmp", tif: "tif", tiff: "tif", cr2: "tif", nef: "tif",
  dng: "tif", raf: "raf", orf: "orf", rw2: "rw2", x3f: "x3f", crw: "crw", psd: "psd", mov: "mov", mp4: "mov",
  m4a: "mov", mkv: "mkv", webm: "mkv", avi: "riff", wav: "riff", mpg: "mpg", mpeg: "mpg", flv: "flv", wmv: "asf",
  wma: "asf", mp3: "mp3", flac: "flac", ogg: "ogg", doc: "doc", xls: "doc", ppt: "doc", docx: "zip",
  xlsx: "zip", pptx: "zip", zip: "zip", pdf: "pdf", txt: "txt", rtf: "txt", htm: "txt", html: "txt",
  rar: "rar", "7z": "7z", gz: "gz", tar: "tar", pst: "pst", sqlite: "sqlite",
};

/** The families to search for. An empty list means every type PhotoRec knows. */
const families = (files: Deleted[]) =>
  [...new Set(files.map((f) => FAMILIES[f.name.split(".").pop()!.toLowerCase()]).filter(Boolean))];

/** Files listed per folder before the rest are left out of view (they stay selectable). */
const SHOWN = 500;

const node = (name: string): Node => ({ name, folders: new Map(), files: [], ids: [] });

function tree(files: Deleted[]): Node {
  const root = node("Whole volume");
  for (const file of files) {
    let at = root;
    at.ids.push(file.id);
    for (const part of file.folder ? file.folder.split("\\") : []) {
      let next = at.folders.get(part);
      if (!next) at.folders.set(part, (next = node(part)));
      at = next;
      at.ids.push(file.id);
    }
    at.files.push(file);
  }
  return root;
}

const size = (b: number) =>
  b >= 1048576 ? `${(b / 1048576).toFixed(1)} MB` : `${Math.ceil(b / 1024)} KB`;

type FolderProps = { at: Node; picked: Set<number>; pick: (ids: number[], on: boolean) => void; start?: boolean };

function Folder({ at, picked, pick, start = false }: FolderProps) {
  const [open, setOpen] = useState(start);
  const count = at.ids.filter((id) => picked.has(id)).length;
  return (
    <li>
      <div className="row">
        <button type="button" aria-expanded={open} aria-label={`Show ${at.name}`} onClick={() => setOpen(!open)}>
          {open ? "▾" : "▸"}
        </button>
        <label className="check">
          <input type="checkbox" checked={count === at.ids.length}
            ref={(box) => { if (box) box.indeterminate = count > 0 && count < at.ids.length; }}
            onChange={(e) => pick(at.ids, e.currentTarget.checked)} />
          <b>{at.name}</b> <small>{at.ids.length.toLocaleString()} files</small>
        </label>
      </div>
      {open && (
        <ul>
          {[...at.folders.values()].sort((a, b) => a.name.localeCompare(b.name)).map((child) => (
            <Folder key={child.name} at={child} picked={picked} pick={pick} />
          ))}
          {at.files.slice(0, SHOWN).map((f) => (
            <li key={f.id}>
              <label className="check">
                <input type="checkbox" checked={picked.has(f.id)}
                  onChange={(e) => pick([f.id], e.currentTarget.checked)} />
                {f.name} <small>{size(f.size)} · {f.condition}</small>
              </label>
            </li>
          ))}
          {at.files.length > SHOWN && (
            <li><small>{at.files.length - SHOWN} more files not shown. Ticking the folder includes them.</small></li>
          )}
        </ul>
      )}
    </li>
  );
}

type Props = { source: number; volumes: { letter: string; fs?: string }[]; folder: string };

/** Deleted files on one volume, shown as folders, with the chosen ones copied out. */
export default function Undelete({ source, volumes, folder }: Props) {
  const listable = volumes.filter((v) => ["NTFS", "FAT32", "exFAT"].includes(v.fs ?? "")).map((v) => v.letter);
  const [chosen, setChosen] = useState("");
  const [only, setOnly] = useState("");
  // A folder path decides the volume; without one the list below does.
  const typed = /^[a-z]:/i.exec(only.trim())?.[0].toUpperCase();
  const letter = typed ?? (listable.includes(chosen) ? chosen : (listable[0] ?? ""));
  const within = only.trim().slice(typed ? 2 : 0);
  const reset = () => { setFiles(null); setPicked(new Set()); setMessage(""); setWarnings([]); };
  const [files, setFiles] = useState<Deleted[] | null>(null);
  const [picked, setPicked] = useState<Set<number>>(new Set());
  const [message, setMessage] = useState("");
  const [failed, setFailed] = useState<string[]>([]);
  const [warnings, setWarnings] = useState<string[]>([]);
  const [busy, setBusy] = useState(false);
  const root = useMemo(() => (files ? tree(files) : null), [files]);

  const pick = (ids: number[], on: boolean) =>
    setPicked((now) => {
      const next = new Set(now);
      for (const id of ids) {
        if (on) next.add(id);
        else next.delete(id);
      }
      return next;
    });

  async function run(wait: string, work: () => Promise<void>) {
    setBusy(true);
    setMessage(wait);
    setFailed([]);
    try {
      await work();
    } catch (e) {
      setMessage(String(e));
    } finally {
      setBusy(false);
    }
  }

  const list = () => run("Reading the file table. This can take a few minutes.", async () => {
    setFiles(null);
    setPicked(new Set());
    setWarnings([]);
    if (!listable.includes(letter)) throw `${letter} is not an NTFS, FAT32 or exFAT volume on the drive selected on the left.`;
    const { files: found, warnings } = await invoke<Scanned>("undelete_scan", { source, letter, within });
    setFiles(found);
    setWarnings(warnings);
    // A scan of one folder starts with everything ticked, ready to recover.
    if (within) setPicked(new Set(found.map((file) => file.id)));
    setMessage(found.length
      ? `${found.length.toLocaleString()} deleted files are recorded with their names.`
      // A search that left something out cannot say that nothing is recorded.
      : warnings.length
        ? `No deleted files were found in the parts of ${only.trim() || letter} that could be searched.`
        : `No deleted files are still recorded in ${only.trim() || letter}.`);
  });

  const types = files ? families(files) : [];

  // Asked for, never automatic: PhotoRec reads the whole volume and writes what it finds.
  const deep = () => run("Starting PhotoRec…", async () => {
    await invoke("start_recovery", {
      method: "photorec", source, folder: folder.trim(), types, volume: letter,
    });
    setMessage(`PhotoRec is scanning ${letter} for ${types.join(", ")}. Its results appear under Deep scan activity.`);
  });

  const recover = () => run("Recovering. Keep the app open.", async () => {
    const done = await invoke<Restored>("undelete_recover", {
      source, letter, ids: [...picked], folder: folder.trim(),
    });
    setMessage(`Saved ${done.saved} of ${picked.size} files to ${done.folder}`);
    setFailed(done.failed);
  });

  return (
    <div className="card">
      <h2>Recover deleted files by folder (NTFS, FAT32, exFAT)</h2>
      <small>
        Keeps names and folders, and only reads the source drive. "good" means the space has not been reused;
        it does not prove the content is intact. Open the files to check them. "unverified" (memory cards, USB
        sticks) means the drive no longer records where the pieces were: the file was taken as one unbroken run
        and may come back damaged. "unknown" means reuse could not be checked.
      </small>
      {!listable.length ? <div>This drive has no NTFS, FAT32 or exFAT volume with a drive letter. Use the deep scan below.</div> : (
        <>
        <div className="row">
          <FolderField title="Folder to scan (leave empty for the whole volume)" value={only}
            onChange={(f) => { setOnly(f); reset(); }} />
          <button disabled={busy} onClick={list}>{only.trim() ? "Scan this folder" : "Scan whole volume"}</button>
        </div>
        <small>If the folder itself was deleted, choose the folder that held it, or type its old path.</small>
        <div className="row">
          <label>
            Volume
            <select value={letter} disabled={busy}
              onChange={(e) => { setChosen(e.currentTarget.value); setOnly(""); reset(); }}>
              {listable.map((l) => <option key={l}>{l}</option>)}
            </select>
          </label>
          <button disabled={busy || !picked.size || !folder.trim()} onClick={recover}>
            Recover {picked.size.toLocaleString()} selected
          </button>
          <button disabled={busy || !types.length || !folder.trim()} onClick={deep}>
            Also search by file type (PhotoRec)
          </button>
        </div>
        {types.length > 0 && (
          <small>
            PhotoRec searches the whole volume for {types.join(", ")}. It cannot limit itself to a folder and
            loses file names.
          </small>
        )}
        </>
      )}
      {picked.size > 0 && !folder.trim() && <div>! Choose where to save at the top first.</div>}
      {message && <div role="status">{message}</div>}
      {warnings.map((w) => <div key={w} role="alert">! {w}</div>)}
      {failed.length > 0 && <pre>{failed.slice(0, 50).join("\n")}</pre>}
      {root && root.ids.length > 0 && (
        <ul className="tree"><Folder at={root} picked={picked} pick={pick} start /></ul>
      )}
    </div>
  );
}
