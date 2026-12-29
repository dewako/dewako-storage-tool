import Icon from "./icons";
// Archive manager: open a DSB archive, see whether it is complete, unlock it, read its
// metadata, check it, extract files, browse a partition, export the metadata, and run
// a restore test. Every action runs in the backup engine.
import { useEffect, useMemo, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { open, save } from "@tauri-apps/plugin-dialog";
import {
  ArchiveInfo, FileEntry, Issues, JobPanel, Verification, errText, mb, secs, useJob, when,
} from "./backupShared";

const RECENT = "dewako.archives.recent";
type DirEntry = { name: string; path: string; dir: boolean; link: boolean; size: number; modified: number };

function recentList(): string[] {
  try { const r = JSON.parse(localStorage.getItem(RECENT) || "[]"); return Array.isArray(r) ? r.filter((x) => typeof x === "string") : []; } catch { return []; }
}

const completenessText = {
  complete: "Complete",
  incomplete: "Incomplete — interrupted or still being written; not a usable backup",
  "missing-parts": "Parts are missing",
} as const;

export default function Archives({ onRestore }: { onRestore?: (path: string) => void }) {
  const [path, setPath] = useState("");
  const [info, setInfo] = useState<ArchiveInfo | null>(null);
  const [err, setErr] = useState("");
  const [busy, setBusy] = useState(false);
  const [secret, setSecret] = useState("");
  const [secretKind, setSecretKind] = useState<"password" | "recovery">("password");
  const [recent, setRecent] = useState<string[]>(recentList);
  const [files, setFiles] = useState<FileEntry[] | null>(null);
  const [filter, setFilter] = useState("");
  const [picked, setPicked] = useState<Set<string>>(new Set());
  const [overwrite, setOverwrite] = useState(false);
  const [mounted, setMounted] = useState<{ root: string; archive: string; part: number } | null>(null);
  const [dir, setDir] = useState("");
  const [entries, setEntries] = useState<DirEntry[]>([]);
  const [browsePicked, setBrowsePicked] = useState<Set<string>>(new Set());
  const [msg, setMsg] = useState("");
  const [lastJobResult, setLastJobResult] = useState<{ kind: string; result: any } | null>(null);

  const job = useJob((j) => {
    if (j.finished) setLastJobResult({ kind: j.kind, result: j.result });
    if (j.kind === "mount") refreshMount();
    // A check or restore test, passed or not, changes whether the archive can be restored.
    if (j.kind === "validate" || j.kind === "restore-test") refreshInfo();
  });
  const running = !!job?.running;

  const refreshMount = () => invoke<typeof mounted>("archive_mounted").then((m) => {
    setMounted(m);
    if (m) browse(m.root);
  }).catch(() => {});
  useEffect(() => { refreshMount(); }, []);
  const refreshInfo = () => { if (path) invoke<ArchiveInfo>("archive_open", { path }).then(setInfo).catch(() => {}); };

  const load = async (p: string) => {
    setBusy(true); setErr(""); setInfo(null); setFiles(null); setPicked(new Set()); setLastJobResult(null);
    try {
      const i = await invoke<ArchiveInfo>("archive_open", { path: p });
      setInfo(i); setPath(p);
      const next = [p, ...recent.filter((x) => x !== p)].slice(0, 10);
      setRecent(next); localStorage.setItem(RECENT, JSON.stringify(next));
      if (i.manifest?.kind === "files") loadFiles(p);
    } catch (e) { setErr(errText(e)); }
    finally { setBusy(false); }
  };
  const pick = async () => {
    const p = await open({ title: "Open a DSB archive", filters: [{ name: "DSB archive", extensions: ["dsb", "partial", "unverified", "002", "003"] }, { name: "All files", extensions: ["*"] }] });
    if (typeof p === "string") load(p);
  };
  const loadFiles = (p: string) => invoke<FileEntry[]>("archive_files", { path: p }).then(setFiles).catch(() => setFiles(null));

  const unlock = async () => {
    setBusy(true); setErr("");
    try {
      const i = await invoke<ArchiveInfo>("archive_unlock", { path, secret, kind: secretKind });
      setInfo(i); setSecret("");
      if (i.manifest?.kind === "files") loadFiles(path);
    } catch (e) { setErr(errText(e)); }
    finally { setBusy(false); }
  };
  const lock = async () => {
    await invoke("archive_lock", { path }).catch(() => {});
    load(path);
  };

  const act = async (cmd: string, args: Record<string, unknown>) => {
    setErr(""); setLastJobResult(null);
    try { await invoke(cmd, args); } catch (e) { setErr(errText(e)); }
  };
  const exportMeta = async () => {
    const dest = await save({ title: "Export the archive's metadata", defaultPath: (info?.path.split(/[\\/]/).pop() ?? "archive") + ".json", filters: [{ name: "JSON", extensions: ["json"] }] });
    if (!dest) return;
    try { await invoke("archive_export_metadata", { path, dest }); setMsg(`Metadata written to ${dest}.`); } catch (e) { setErr(errText(e)); }
  };
  const folder = async (title: string) => {
    const p = await open({ directory: true, title });
    return typeof p === "string" ? p : null;
  };
  const extract = async (all: boolean) => {
    const dest = await folder("Extract to which folder?");
    if (dest) act("archive_extract", { path, wanted: all ? [] : [...picked], dest, overwrite });
  };
  const salvage = async () => {
    const dest = await folder("Folder to salvage into (a new folder is made inside it)");
    if (dest) act("archive_salvage", { path, dest });
  };
  const restoreTest = async () => {
    const f = await folder("Folder for the temporary virtual disk or copy");
    if (f) act("restore_test", { path, folder: f });
  };

  const browse = (d: string) => invoke<DirEntry[]>("archive_browse", { dir: d }).then((l) => { setDir(d); setEntries(l); setBrowsePicked(new Set()); }).catch((e) => setErr(errText(e)));
  const unmount = async () => {
    try { await invoke("archive_unmount"); setMounted(null); setEntries([]); } catch (e) { setErr(errText(e)); }
  };
  const copyOut = async () => {
    const dest = await folder("Copy to which folder?");
    if (dest) act("archive_copy_out", { items: [...browsePicked], dest, overwrite });
  };

  const shown = useMemo(() => {
    if (!files) return [];
    const f = filter.trim().toLowerCase();
    return files.filter((x) => !f || x.path.toLowerCase().includes(f)).slice(0, 2000);
  }, [files, filter]);

  const m = info?.manifest;
  const r = info?.results;
  const toggle = (set: Set<string>, v: string) => { const n = new Set(set); if (n.has(v)) n.delete(v); else n.add(v); return n; };

  return (
    <section className="archives">
      <h2>Archives</h2>
      <div className="row">
        <button onClick={pick} disabled={busy}>Open archive…</button>
        {recent.length > 0 && (
          <select value="" onChange={(e) => e.target.value && load(e.target.value)}>
            <option value="">Recent…</option>
            {recent.map((p) => <option key={p} value={p}>{p}</option>)}
          </select>
        )}
        {info && <button onClick={() => load(path)} disabled={busy}>Reload</button>}
      </div>
      {busy && <p className="sev-info">Reading the archive…</p>}
      {err && <p className="sev-error">{err}</p>}
      {msg && <p className="plan-note" onClick={() => setMsg("")}>{msg}</p>}

      {info && (
        <>
          <div className="card">
            <div className="row spread">
              <b>{info.path}</b>
              <span className={info.completeness === "complete" ? "badge" : "badge danger"}>{completenessText[info.completeness]}</span>
            </div>
            <table className="plan-table">
              <tbody>
                <tr><th>Format</th><td>DSB {info.version} · archive {info.archive_id}</td></tr>
                {m?.kind !== "files" && (info.restore_blocked
                  ? <tr><th>Restore to a disk</th><td className="sev-error">{info.restore_blocked}</td></tr>
                  : m && <tr><th>Restore to a disk</th><td>allowed: every chunk was checked</td></tr>)}
                <tr><th>Created</th><td>{when(info.created)}</td></tr>
                <tr><th>Size</th><td>{mb(info.size)} in {info.parts.length} file(s){info.split ? `, parts of ${mb(info.split)}` : ""}</td></tr>
                <tr><th>Encryption</th><td>{info.encrypted ? `encrypted (${info.key_slots.join(", ")}) — ${info.unlocked ? "unlocked for this session" : "locked"}` : "not encrypted"}</td></tr>
                {info.chunks !== null && <tr><th>Contents</th><td>{info.chunks} chunks, {mb(info.original_bytes ?? 0)} of data, {info.chunk_size >> 20} MiB chunks</td></tr>}
                {info.missing_parts.length > 0 && <tr><th>Missing parts</th><td className="sev-error">{info.missing_parts.map((n) => `part ${n}`).join(", ")} — put them in the same folder as the first part</td></tr>}
              </tbody>
            </table>
            <details>
              <summary>Part files</summary>
              <ul className="issues">{info.parts.map(([p, s]) => <li key={p}>{p} — {mb(s)}</li>)}</ul>
            </details>
            <Issues errors={info.problems} warnings={info.notes} />
          </div>

          {info.encrypted && !info.unlocked && (
            <div className="card">
              <b>Unlock</b>
              <div className="row">
                <div className="switch">
                  <button className={secretKind === "password" ? "on" : ""} onClick={() => setSecretKind("password")}>Password</button>
                  <button className={secretKind === "recovery" ? "on" : ""} onClick={() => setSecretKind("recovery")}>Recovery key</button>
                </div>
                <input type="password" value={secret} onChange={(e) => setSecret(e.target.value)} onKeyDown={(e) => e.key === "Enter" && secret && unlock()} placeholder={secretKind === "password" ? "Password" : "Recovery key"} size={secretKind === "recovery" ? 60 : 30} />
                <button className="primary" disabled={!secret || busy} onClick={unlock}>{busy ? "Unlocking…" : "Unlock"}</button>
              </div>
              <small>Unlocking derives the key with Argon2id (256 MiB of memory); it takes a second or two. The keys stay in memory until you lock the archive or close the app.</small>
            </div>
          )}

          {m && (
            <div className="card">
              <div className="row spread">
                <b>{m.kind === "files" ? "File archive" : m.kind === "disk" ? "Disk image" : "Partition image"}{m.description && ` — ${m.description}`}</b>
                {info.encrypted && <button onClick={lock}>Lock</button>}
              </div>
              <table className="plan-table">
                <tbody>
                  {m.tags.length > 0 && <tr><th>Tags</th><td>{m.tags.join(", ")}</td></tr>}
                  {m.kind !== "files" && <tr><th>Source disk</th><td>{m.source.model} ({mb(m.source.size)}, {m.source.style}, {m.source.logical_sector}-byte sectors{m.source.serial ? `, serial ${m.source.serial}` : ""})</td></tr>}
                  <tr><th>Capture</th><td>{m.method} · {m.mode}</td></tr>
                  <tr><th>Compression</th><td>{m.compression.algorithm}{m.compression.algorithm === "zstd" ? ` level ${m.compression.level}` : ""}</td></tr>
                  <tr><th>Encryption</th><td>{m.encryption}</td></tr>
                  <tr><th>Tool</th><td>{m.tool} · {m.format}</td></tr>
                  {r && <tr><th>Stored</th><td>{mb(r.stored_bytes)} for {mb(r.original_bytes)} read, in {secs(r.elapsed_ms)}{r.sessions > 1 ? `, ${r.sessions} sessions (continued after an interruption)` : ""}</td></tr>}
                  {r && r.unreadable.length > 0 && <tr><th>Unreadable</th><td className="sev-warning">{r.unreadable.length} range(s) of the source could not be read and are zeros in the archive</td></tr>}
                  {r && (r.consistency as string[]).map((c: string, i: number) => <tr key={i}><th>{i === 0 ? "Consistency" : ""}</th><td>{c}</td></tr>)}
                </tbody>
              </table>
              {m.kind !== "files" && (
                <table className="plan-table">
                  <thead><tr><th>#</th><th>Name</th><th>File system</th><th>At</th><th>Size</th><th>Captured</th><th></th></tr></thead>
                  <tbody>
                    {m.partitions.map((p) => (
                      <tr key={p.index}>
                        <td>{p.number}</td>
                        <td>{p.letter ? `${p.letter}: ` : ""}{p.label || p.name || p.kind}</td>
                        <td>{p.fs}</td>
                        <td>{mb(p.offset)}</td>
                        <td>{mb(p.length)}</td>
                        <td>{p.method === "excluded" ? "left out" : `${p.method.replace(/-/g, " ")}, ${mb(p.captured)}`}</td>
                        <td>
                          {p.method !== "excluded" && ["NTFS", "FAT12", "FAT16", "FAT32", "exFAT"].includes(p.fs) && info.completeness === "complete" && (
                            <button disabled={running || !!mounted} onClick={() => act("archive_mount", { path, part: p.index })}>Browse files</button>
                          )}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              )}
              <Issues warnings={m.limitations} />
            </div>
          )}

          <div className="card">
            <b>Actions</b>
            <div className="row">
              <button disabled={running || info.completeness !== "complete"} onClick={() => act("archive_validate", { path, level: "structure" })}>Check structure</button>
              <button disabled={running || info.completeness !== "complete" || (info.encrypted && !info.unlocked)} onClick={() => act("archive_validate", { path, level: "chunks" })}>Check every chunk</button>
              <button disabled={running || info.completeness !== "complete" || (info.encrypted && !info.unlocked)} onClick={restoreTest}>Restore test…</button>
              <button onClick={exportMeta}>Export metadata…</button>
              {m && m.kind !== "files" && onRestore && <button disabled={running || info.completeness !== "complete" || !!info.restore_blocked} onClick={() => onRestore(path)}>Restore…</button>}
              <button disabled={running || (info.encrypted && !info.unlocked)} onClick={salvage}>Salvage…</button>
            </div>
            <small>
              Structure: every record's checksum, the root hash and the trailer{info.encrypted ? " (authenticated when unlocked)" : ""}. Every chunk: also authenticates, decompresses and hash-checks all data{info.encrypted && !info.unlocked ? " — unlock first" : ""}.
              Restore test: restores into a temporary virtual disk (files: a temporary folder), validates it, and deletes it.
              A disk or partition archive can be restored only after every chunk has passed a check; the result is kept beside the archive in a .verify file.
              Salvage: writes whatever can still be read from a damaged or unfinished archive into a new folder, marked unverified; it never writes to a disk.
            </small>
          </div>
        </>
      )}

      <JobPanel job={job} kinds={["validate", "extract", "mount", "restore-test", "salvage"]} />
      {lastJobResult?.kind === "validate" && <p className="card">{lastJobResult.result.summary}</p>}
      {lastJobResult?.kind === "salvage" && <p className="card">{lastJobResult.result.summary}</p>}
      {lastJobResult?.kind === "extract" && <p className="card">{lastJobResult.result.files !== undefined ? `${lastJobResult.result.files} file(s), ${mb(lastJobResult.result.bytes)} extracted` : `${mb(lastJobResult.result.bytes)} copied`}{lastJobResult.result.skipped?.length ? `; ${lastJobResult.result.skipped.length} skipped (already there)` : ""}.</p>}
      {lastJobResult?.kind === "restore-test" && (
        <div className="card"><b>Restore test passed</b><p>{lastJobResult.result.level}</p>{lastJobResult.result.verification && <Verification v={lastJobResult.result.verification} />}</div>
      )}

      {files && (
        <div className="card">
          <div className="row spread">
            <b>Files ({files.length})</b>
            <span className="row">
              <input placeholder="Filter" value={filter} onChange={(e) => setFilter(e.target.value)} />
              <label><input type="checkbox" checked={overwrite} onChange={(e) => setOverwrite(e.target.checked)} /> Replace existing files</label>
              <button disabled={running || picked.size === 0} onClick={() => extract(false)}>Extract {picked.size} selected…</button>
              <button disabled={running} onClick={() => extract(true)}>Extract all…</button>
            </span>
          </div>
          <div className="file-list">
            <table className="plan-table">
              <tbody>
                {shown.map((f) => (
                  <tr key={f.n} className={f.skipped ? "sev-warning" : ""}>
                    <td><input type="checkbox" checked={picked.has(f.path)} disabled={!!f.skipped} onChange={() => setPicked(toggle(picked, f.path))} /></td>
                    <td><Icon name={f.dir ? "folder" : "file"} /> {f.path}</td>
                    <td>{f.dir ? "" : mb(f.size)}</td>
                    <td>{f.skipped ? `not in the archive: ${f.skipped}` : when(f.modified)}</td>
                  </tr>
                ))}
              </tbody>
            </table>
            {shown.length === 2000 && <small>Showing the first 2000; filter to narrow down.</small>}
          </div>
          <small>Extraction checks every chunk it reads (authentication and content hash) and never writes outside the folder you choose.</small>
        </div>
      )}

      {mounted && (
        <div className="card">
          <div className="row spread">
            <b>Browsing partition {mounted.part} of {mounted.archive.split(/[\\/]/).pop()} at {mounted.root} (read only, a temporary virtual disk)</b>
            <button disabled={running} onClick={unmount}>Close</button>
          </div>
          <div className="row">
            <button disabled={dir === mounted.root} onClick={() => browse(dir.replace(/[\\/][^\\/]+[\\/]?$/, "\\").replace(/^(.:)$/, "$1\\"))}>Up</button>
            <code>{dir}</code>
            <label><input type="checkbox" checked={overwrite} onChange={(e) => setOverwrite(e.target.checked)} /> Replace existing files</label>
            <button disabled={running || browsePicked.size === 0} onClick={copyOut}>Copy {browsePicked.size} selected to…</button>
          </div>
          <div className="file-list">
            <table className="plan-table">
              <tbody>
                {entries.map((e) => (
                  <tr key={e.path}>
                    <td><input type="checkbox" checked={browsePicked.has(e.path)} onChange={() => setBrowsePicked(toggle(browsePicked, e.path))} /></td>
                    <td>{e.dir && !e.link ? <button className="link" onClick={() => browse(e.path)}><Icon name="folder" /> {e.name}</button> : <><Icon name={e.link ? "link" : "file"} /> {e.name}</>}</td>
                    <td>{e.dir ? "" : mb(e.size)}</td>
                    <td>{when(e.modified)}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </div>
      )}
    </section>
  );
}
