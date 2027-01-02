import PixelBar from "./PixelBar";
// The backup wizard: ten steps from the source to a reviewed, confirmed start. Every
// figure shown comes from the backup engine (estimate, destination check, benchmark,
// job progress); nothing is simulated.
import { useEffect, useMemo, useState } from "react";
import { useIdentity } from "./identity";
import { invoke } from "@tauri-apps/api/core";
import { open, save } from "@tauri-apps/plugin-dialog";
import { backupPrefs } from "./settings";
import {
  Config, defaults, loadConfig, requestOf, savable, stepProblems, STEPS, joinPath,
} from "./backupPlan";
import {
  Bench, Destination, Disk, Estimate, Issues, JobPanel, Popup, Verification,
  diskName, errText, mb, secs, useJob, when,
} from "./backupShared";

const CONFIGS = "dewako.backup.configs";
const BASIC = [0, 5, 6, 8, 9];
/** The part sizes listed, in MB; 0 is one file. */
const SPLIT_SIZES = [0, 650, 4000, 4096, 25000];

type Strength = { score: number; label: string };
type CapRow = { fs: string; cells: [string, string][]; summary: string };

function readConfigs(): Record<string, unknown> {
  try { return JSON.parse(localStorage.getItem(CONFIGS) || "{}") ?? {}; } catch { return {}; }
}

const supportClass = (s: string) =>
  s === "fully-supported" || s === "fully supported" ? "sev-info" : s.startsWith("unsupported") ? "sev-error" : "sev-warning";
const supportText = (s: string) => s.replace(/-/g, " ");

function DiskMap({ disk, picked, onToggle }: { disk: Disk; picked: (offset: number) => boolean; onToggle?: (offset: number) => void }) {
  const parts = [...disk.partitions].sort((a, b) => a.offset - b.offset);
  return (
    <div className="plan-bar">
      {parts.map((p) => (
        <button
          key={p.offset}
          className={`plan-seg ${picked(p.offset) ? "changed" : ""}`}
          style={{ flexGrow: Math.max(p.size / disk.size, 0.04) }}
          disabled={!onToggle}
          onClick={() => onToggle?.(p.offset)}
          title={`Partition ${p.number} at ${mb(p.offset)}`}
        >
          <b>{p.letter ? `${p.letter}: ` : ""}{p.label || p.fs || p.type || `Partition ${p.number}`}</b>
          <small>{p.fs || "no file system"} · {mb(p.size)}</small>
          {picked(p.offset) && <small className="tag">included</small>}
        </button>
      ))}
    </div>
  );
}

export default function Backup() {
  const ident = useIdentity();
  const today = useMemo(() => new Date(), []);
  const [cfg, setCfg] = useState<Config>(() => defaults(today, backupPrefs()));
  const set = (p: Partial<Config>) => { setCfg((c) => ({ ...c, ...p })); setStarted(false); };
  const [advanced, setAdvanced] = useState(false);
  /** "custom…" was chosen, so the size box stays open while a listed size is typed in it. */
  const [customSplit, setCustomSplit] = useState(false);
  const splitIsCustom = cfg.splitMb !== 0 && (customSplit || !SPLIT_SIZES.includes(cfg.splitMb));
  const [step, setStep] = useState(0);
  const [disks, setDisks] = useState<Disk[]>([]);
  const [caps, setCaps] = useState<{ capabilities: string[]; rows: CapRow[] } | null>(null);
  const [est, setEst] = useState<Estimate | null>(null);
  const [estErr, setEstErr] = useState("");
  const [estBusy, setEstBusy] = useState(false);
  const [password, setPassword] = useState("");
  const [confirmPw, setConfirmPw] = useState("");
  const [showPw, setShowPw] = useState(false);
  const [strength, setStrength] = useState<Strength>({ score: 0, label: "" });
  const [recoveryKey, setRecoveryKey] = useState("");
  const [keySaved, setKeySaved] = useState(false);
  const [dest, setDest] = useState<Destination | null>(null);
  const [bench, setBench] = useState<Bench[] | null>(null);
  const [benchBusy, setBenchBusy] = useState(false);
  const [benchErr, setBenchErr] = useState("");
  const [configs, setConfigs] = useState<Record<string, unknown>>(readConfigs);
  const [configName, setConfigName] = useState("");
  const [confirmed, setConfirmed] = useState(false);
  const [startErr, setStartErr] = useState("");
  // Set once a backup starts; the password is cleared then, so Review shows this instead of a password error.
  const [started, setStarted] = useState(false);
  const [interrupted, setInterrupted] = useState<any[]>([]);
  const [resumeOf, setResumeOf] = useState<any | null>(null);
  const [resumePw, setResumePw] = useState("");
  const [msg, setMsg] = useState("");
  const job = useJob(() => loadInterrupted());

  const running = !!job?.running;
  const disk = disks.find((d) => d.number === cfg.disk) ?? null;
  const visible = advanced ? STEPS.map((_, i) => i) : BASIC;

  const loadDisks = () => invoke<Disk[]>("backup_disks").then(setDisks).catch((e) => setMsg(errText(e)));
  const loadInterrupted = () => invoke<any[]>("backup_interrupted").then((l) => setInterrupted(l.filter((j) => j.kind === "backup"))).catch(() => {});
  useEffect(() => {
    loadDisks();
    loadInterrupted();
    invoke<{ capabilities: string[]; rows: CapRow[] }>("backup_capabilities").then(setCaps).catch(() => {});
  }, []);

  // What the backup would capture, from the engine (reads only; no snapshot or lock).
  const estKey = JSON.stringify([cfg.kind, cfg.disk, cfg.wholeDisk, cfg.parts, cfg.excluded, cfg.files, cfg.method, cfg.rawAllowed, cfg.live, cfg.perfMode, cfg.custom, cfg.onError]);
  useEffect(() => {
    const r = requestOf(cfg);
    if ((cfg.kind === "disk" && !r.source) || (cfg.kind === "files" && !cfg.files.length) || (r.source && !r.source.whole_disk && !r.source.parts.length)) {
      setEst(null); setEstErr(""); return;
    }
    let live = true;
    setEstBusy(true);
    const t = setTimeout(() => {
      invoke<Estimate>("backup_estimate", { source: r.source, files: r.files, perfMode: r.perf_mode, perf: r.perf, onError: r.on_error })
        .then((e) => { if (live) { setEst(e); setEstErr(""); } })
        .catch((e) => { if (live) { setEst(null); setEstErr(errText(e)); } })
        .finally(() => live && setEstBusy(false));
    }, 300);
    return () => { live = false; clearTimeout(t); };
  }, [estKey]);

  // Destination check: free space, same disk, existing archive, file system.
  const lockedParts = (est?.volumes ?? []).filter((v) => v.mode === "lock").map((v) => v.offset);
  // Windows boot partitions read without a lock: only read-back would notice a change during the backup.
  const openWarning = (est?.volumes ?? []).some((v) => v.mode === "open") && cfg.verify !== "readback"
    ? ["The Windows boot partition is read without a lock. Choose read-back verification so that any change Windows makes to it during the backup is found."]
    : [];
  useEffect(() => {
    if (!cfg.folder || !cfg.name) { setDest(null); return; }
    const t = setTimeout(() => {
      invoke<Destination>("backup_destination", { path: joinPath(cfg.folder, cfg.name), sourceDisk: cfg.kind === "disk" ? cfg.disk : null, lockedParts, bytes: est?.bytes ?? 0 })
        .then(setDest).catch((e) => setDest({ folder_exists: false, exists: false, free: null, fs: "", disk: null, same_disk: false, warnings: [], errors: [errText(e)] }));
    }, 250);
    return () => clearTimeout(t);
  }, [cfg.folder, cfg.name, cfg.disk, cfg.kind, est?.bytes, lockedParts.join(",")]);

  useEffect(() => {
    if (!password) { setStrength({ score: 0, label: "" }); return; }
    const t = setTimeout(() => invoke<Strength>("backup_password_strength", { password }).then(setStrength).catch(() => {}), 150);
    return () => clearTimeout(t);
  }, [password]);

  useEffect(() => {
    if (cfg.encrypt && cfg.useRecoveryKey && !recoveryKey) {
      invoke<string>("backup_new_recovery_key").then((k) => { setRecoveryKey(k); setKeySaved(false); });
    }
  }, [cfg.encrypt, cfg.useRecoveryKey, recoveryKey]);

  const state = { password, confirm: confirmPw, strength: strength.score, keySaved, destErrors: dest?.errors ?? [], estimateOk: !!est && !estErr };
  const problems = (i: number) => stepProblems(i, cfg, state);
  const allProblems = visible.filter((i) => i !== 9).flatMap((i) => problems(i).map((p) => `${STEPS[i]}: ${p}`));
  const estimateProblem = estErr ? [`Source: ${estErr}`] : !est && stepProblems(0, cfg, { password, confirm: confirmPw, strength: 0, keySaved, destErrors: [], estimateOk: false }).length === 0 ? ["Source: still being read; wait a moment."] : [];
  const blockers = [...estimateProblem, ...allProblems.filter((p) => !estimateProblem.length || !p.startsWith("File systems"))];

  const go = (dir: 1 | -1) => {
    const at = visible.indexOf(step);
    const next = visible[Math.min(visible.length - 1, Math.max(0, at + dir))];
    setStep(next);
  };

  const pickFolder = async (key: "folder" | "restoreTestFolder") => {
    const p = await open({ directory: true, title: "Choose a folder" });
    if (typeof p === "string") set({ [key]: p } as Partial<Config>);
  };
  const addFiles = async (directory: boolean) => {
    const p = await open({ directory, multiple: true, title: directory ? "Add folders" : "Add files" });
    const list = Array.isArray(p) ? p : typeof p === "string" ? [p] : [];
    if (list.length) set({ files: [...new Set([...cfg.files, ...list])] });
  };

  const saveKey = async () => {
    const p = await save({ title: "Save the recovery key", defaultPath: cfg.name.replace(/\.dsb$/i, "") + " recovery key.txt", filters: [{ name: "Text", extensions: ["txt"] }] });
    if (!p) return;
    const text = `Dewako Storage Suite recovery key\r\nArchive: ${cfg.name}\r\nCreated: ${new Date().toLocaleString()}\r\n\r\n${recoveryKey}\r\n\r\nKeep this file away from the archive. Anyone with it can unlock the archive.\r\n`;
    try { await invoke("backup_save_text", { path: p, text }); setKeySaved(true); setMsg(`Recovery key saved to ${p}.`); } catch (e) { setMsg(errText(e)); }
  };
  const copyKey = async () => {
    try { await navigator.clipboard.writeText(recoveryKey); setKeySaved(true); setMsg("Recovery key copied. Paste it somewhere safe now."); } catch (e) { setMsg(errText(e)); }
  };

  const runBench = async () => {
    setBenchBusy(true); setBenchErr(""); setBench(null);
    try { setBench(await invoke<Bench[]>("backup_benchmark", { disk: cfg.kind === "disk" ? cfg.disk : null, writeFolder: cfg.folder || null })); }
    catch (e) { setBenchErr(errText(e)); }
    finally { setBenchBusy(false); }
  };

  const saveConfig = () => {
    const name = configName.trim();
    if (!name) return;
    const next = { ...configs, [name]: savable(cfg) };
    localStorage.setItem(CONFIGS, JSON.stringify(next));
    setConfigs(next);
    setMsg(`Configuration "${name}" saved (passwords and keys are never saved).`);
  };
  const useConfig = (name: string) => {
    const c = loadConfig(configs[name], today);
    if (!c) return;
    const d = disks.find((x) => x.number === c.disk);
    if (c.kind === "disk" && c.disk !== null && (!d || d.id !== c.diskId)) {
      setMsg(`"${name}" was made for a disk that is not connected now (or changed). Choose the source again.`);
      c.disk = null; c.diskId = ""; c.parts = []; c.excluded = [];
    }
    setCfg(c); setConfigName(name); setStep(0); setConfirmed(false); setStarted(false);
  };
  const deleteConfig = (name: string) => {
    const next = { ...configs };
    delete next[name];
    localStorage.setItem(CONFIGS, JSON.stringify(next));
    setConfigs(next);
  };

  const start = async () => {
    setStartErr("");
    try {
      await invoke("backup_start", { request: requestOf(cfg, { password, recoveryKey }) });
      setPassword(""); setConfirmPw(""); setConfirmed(false); setStarted(true);
    } catch (e) { setStartErr(errText(e)); }
  };

  const resume = async () => {
    try {
      await invoke("backup_resume", { id: resumeOf.id, password: resumePw || null });
      setResumeOf(null); setResumePw("");
    } catch (e) { setMsg(errText(e)); }
  };
  const forget = async (id: string, deletePartial: boolean) => {
    try { await invoke("backup_forget", { id, deletePartial }); loadInterrupted(); } catch (e) { setMsg(errText(e)); }
  };

  const pickDisk = (d: Disk) => set({ disk: d.number, diskId: d.id, parts: [], excluded: [] });
  const togglePart = (offset: number) => {
    if (cfg.wholeDisk) set({ excluded: cfg.excluded.includes(offset) ? cfg.excluded.filter((o) => o !== offset) : [...cfg.excluded, offset] });
    else set({ parts: cfg.parts.includes(offset) ? cfg.parts.filter((o) => o !== offset) : [...cfg.parts, offset] });
  };
  const included = (offset: number) => (cfg.wholeDisk ? !cfg.excluded.includes(offset) : cfg.parts.includes(offset));

  const result = job?.kind === "backup" && job.finished ? job.result : null;

  return (
    <section className="backup">
      <div className="row spread">
        <h2>Backup</h2>
        <div className="switch">
          <button className={!advanced ? "on" : ""} onClick={() => { setAdvanced(false); if (!BASIC.includes(step)) setStep(0); }}>Basic</button>
          <button className={advanced ? "on" : ""} onClick={() => setAdvanced(true)}>Advanced</button>
        </div>
      </div>
      <p className="sev-info">
        Makes a DSB archive of a disk, chosen partitions, or files and folders. Backups run when you start them; there are no scheduled backups.
        {!advanced && " Basic mode uses automatic choices for capture, live mode and performance; switch to Advanced to see or change them."}
      </p>
      {msg && <p className="plan-note" onClick={() => setMsg("")}>{msg}</p>}

      {interrupted.length > 0 && (
        <div className="card">
          <b>Interrupted backups</b>
          <ul className="plan-queue">
            {interrupted.map((j) => (
              <li key={j.id}>
                <div className="row spread">
                  <span>{j.request?.destination} · started {when(j.created)} · {j.pieces_done} pieces written · {j.partial_exists ? "partial archive present" : "partial archive missing"}</span>
                  <span className="row">
                    <button disabled={running || !j.partial_exists} onClick={() => setResumeOf(j)}>Continue</button>
                    <button disabled={running} onClick={() => forget(j.id, false)}>Forget</button>
                    <button disabled={running} onClick={() => forget(j.id, true)}>Forget and delete partial files</button>
                  </span>
                </div>
              </li>
            ))}
          </ul>
          <small>Continuing checks that the source still matches the saved plan; if it changed, the backup must start again.</small>
        </div>
      )}

      <div className="card row">
        <label>Saved configurations{" "}
          <select value="" onChange={(e) => e.target.value && useConfig(e.target.value)}>
            <option value="">Load…</option>
            {Object.keys(configs).map((n) => <option key={n} value={n}>{n}</option>)}
          </select>
        </label>
        <label>Name <input value={configName} onChange={(e) => setConfigName(e.target.value)} placeholder="e.g. Weekly data disk" /></label>
        <button disabled={!configName.trim()} onClick={saveConfig}>Save configuration</button>
        {configs[configName] !== undefined && <button onClick={() => deleteConfig(configName)}>Delete</button>}
      </div>

      <ol className="steps">
        {visible.map((i, n) => (
          <li key={i}>
            <button className={i === step ? "on" : ""} disabled={running} onClick={() => setStep(i)}>
              {n + 1}. {STEPS[i]}{problems(i).length > 0 && i !== step && i < step ? " ⚠" : ""}
            </button>
          </li>
        ))}
      </ol>

      <fieldset className="card wizard" disabled={running}>
        <legend>{STEPS[step]}</legend>

        {step === 0 && (
          <>
            <div className="switch">
              <button className={cfg.kind === "disk" ? "on" : ""} onClick={() => set({ kind: "disk" })}>Disk or partitions</button>
              <button className={cfg.kind === "files" ? "on" : ""} onClick={() => set({ kind: "files" })}>Files and folders</button>
            </div>
            {cfg.kind === "disk" ? (
              <>
                <div className="row"><button onClick={loadDisks}>Refresh disks</button></div>
                <div className="backup-disks">
                  {disks.map((d) => (
                    <label key={d.number} className={`card pick ${cfg.disk === d.number ? "on" : ""}`}>
                      <input type="radio" name="src" checked={cfg.disk === d.number} disabled={!d.responding} onChange={() => pickDisk(d)} />
                      <b>{diskName(d)}</b>
                      <small>{d.style} · {d.bus || "bus unknown"} · {d.sector}-byte sectors{d.physical_sector ? ` (physical ${d.physical_sector})` : ""} · {d.partitions.length} partitions{d.system ? " · holds Windows" : ""}{d.serial ? ` · serial ${d.serial}` : ""}</small>
                      {!d.responding && <span className="badge danger">not responding</span>}
                    </label>
                  ))}
                </div>
                {disk && (
                  <>
                    <div className="switch">
                      <button className={cfg.wholeDisk ? "on" : ""} onClick={() => set({ wholeDisk: true, parts: [] })}>Whole disk</button>
                      <button className={!cfg.wholeDisk ? "on" : ""} onClick={() => set({ wholeDisk: false, excluded: [] })}>Chosen partitions</button>
                    </div>
                    <p className="sev-info">{cfg.wholeDisk ? "Click a partition to leave it out. The partition table and boot areas are always included." : "Click the partitions to back up."}</p>
                    <DiskMap disk={disk} picked={included} onToggle={togglePart} />
                  </>
                )}
              </>
            ) : (
              <>
                <div className="row">
                  <button onClick={() => addFiles(false)}>Add files…</button>
                  <button onClick={() => addFiles(true)}>Add folders…</button>
                  {cfg.files.length > 0 && <button onClick={() => set({ files: [] })}>Clear</button>}
                </div>
                <ul className="issues">{cfg.files.map((f) => <li key={f}>{f} <button onClick={() => set({ files: cfg.files.filter((x) => x !== f) })}>Remove</button></li>)}</ul>
              </>
            )}
            {estBusy && <p className="sev-info">Reading the source…</p>}
            {est && !estBusy && (
              <p>
                {cfg.kind === "disk" ? `Up to ${mb(est.bytes)} will be read from ${est.parts.filter((p) => p.method !== "excluded").length} partition(s) and the disk's table areas.` : `${est.files} files in ${est.folders} folders, ${mb(est.bytes)}.`}
              </p>
            )}
            <Issues errors={estErr ? [estErr] : []} warnings={est?.skipped.slice(0, 20) ?? []} />
          </>
        )}

        {step === 1 && (
          <>
            {cfg.kind === "files" ? <p>File backups store each file's data and attributes; there is no capture method to choose.</p> : (
              <>
                <label className="choice"><input type="radio" checked={cfg.method === "auto"} onChange={() => set({ method: "auto" })} /> <b>Automatic</b> — used space where the file system is fully supported, every sector elsewhere.</label>
                <label className="choice"><input type="radio" checked={cfg.method === "used"} onChange={() => set({ method: "used" })} /> <b>Intelligent (used space only)</b> — only allocated clusters and file-system structures. Free space is not stored, so deleted files there cannot be recovered from the archive.</label>
                <label className="choice"><input type="radio" checked={cfg.method === "every"} onChange={() => set({ method: "every" })} /> <b>Sector by sector</b> — every sector of each partition, used or not. Larger and slower; keeps deleted-file traces and unknown file systems.</label>
                <label className="choice"><input type="checkbox" checked={cfg.rawAllowed} onChange={(e) => set({ rawAllowed: e.target.checked })} /> Back up partitions with a file system this app cannot read, sector by sector (otherwise they stop the backup).</label>
              </>
            )}
          </>
        )}

        {step === 2 && (
          <>
            {est && est.parts.length > 0 && (
              <table className="plan-table">
                <thead><tr><th>Partition</th><th>File system</th><th>Support</th><th>Captured as</th><th>Bytes</th><th>Notes</th></tr></thead>
                <tbody>
                  {est.parts.map((p) => (
                    <tr key={p.index}>
                      <td>{p.letter ? `${p.letter}: ` : ""}#{p.number} {p.label}</td>
                      <td>{p.fs}</td>
                      <td className={supportClass(p.support)}>{supportText(p.support)}</td>
                      <td>{supportText(p.method)}</td>
                      <td>{mb(p.captured)}</td>
                      <td>{p.notes.join(" ")}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            )}
            <Issues errors={estErr ? [estErr] : []} warnings={est?.limitations ?? []} />
            {caps && (
              <details open={advanced}>
                <summary>What each file system supports</summary>
                <div className="scroll-x">
                  <table className="plan-table caps">
                    <thead><tr><th>File system</th>{caps.capabilities.map((c) => <th key={c}>{c}</th>)}</tr></thead>
                    <tbody>
                      {caps.rows.map((r) => (
                        <tr key={r.fs}><th>{r.fs}</th>{r.cells.map(([s, why], i) => <td key={i} className={supportClass(s)} title={why}>{supportText(s)}</td>)}</tr>
                      ))}
                    </tbody>
                  </table>
                </div>
                <small>Hover a cell for the reason. Statuses are backed by tests listed in docs/BACKUP.md.</small>
              </details>
            )}
          </>
        )}

        {step === 3 && (
          <>
            {cfg.kind === "files" ? (
              <>
                <label className="choice"><input type="radio" checked={cfg.filesLive === "auto"} onChange={() => set({ filesLive: "auto" })} /> <b>Automatic</b> — a VSS snapshot for files on NTFS, direct reading elsewhere.</label>
                <label className="choice"><input type="radio" checked={cfg.filesLive === "vss"} onChange={() => set({ filesLive: "vss" })} /> <b>Always a snapshot</b> — fails for files not on NTFS.</label>
                <label className="choice"><input type="radio" checked={cfg.filesLive === "none"} onChange={() => set({ filesLive: "none" })} /> <b>No snapshot</b> — files open in other programs are skipped and listed.</label>
              </>
            ) : (
              <>
                {ident?.winpe && <p className="sev-info">In the recovery environment nothing runs from these disks and VSS does not exist: every volume is locked (offline) whatever is chosen here.</p>}
                <label className="choice"><input type="radio" checked={cfg.live === "auto"} onChange={() => set({ live: "auto" })} /> <b>Automatic</b> — VSS snapshot for NTFS volumes, lock the others.</label>
                <label className="choice"><input type="radio" checked={cfg.live === "vss"} onChange={() => set({ live: "vss" })} /> <b>Live (VSS)</b> — every mounted volume through a snapshot (NTFS only).</label>
                <label className="choice"><input type="radio" checked={cfg.live === "offline"} onChange={() => set({ live: "offline" })} /> <b>Offline</b> — lock each volume so nothing can write to it while it is read. Programs using it must close.</label>
                <label className="choice danger-choice"><input type="checkbox" checked={cfg.forceDismount} onChange={(e) => set({ forceDismount: e.target.checked })} /> Unmount volumes that other programs hold open. <b className="sev-error">Their open files on those volumes stop working.</b> Not saved in configurations.</label>
                {est && est.volumes.length > 0 && (
                  <table className="plan-table">
                    <thead><tr><th>Volume</th><th>File system</th><th>How it is kept still</th><th>Consistency</th></tr></thead>
                    <tbody>{est.volumes.map((v) => <tr key={v.offset}><td>{v.letter ? `${v.letter}:` : mb(v.offset)}</td><td>{v.fs}</td><td>{v.mode === "vss" ? "VSS snapshot" : v.mode === "lock" ? "volume locked" : v.mode === "open" ? "read without a lock (Windows boot partition)" : "not mounted"}</td><td>{v.consistency}</td></tr>)}</tbody>
                  </table>
                )}
                <p className="sev-info">A VSS snapshot here is crash-consistent: the volume as it was at one instant, like after a power cut. Applications are not asked to flush their data first.</p>
                <Issues errors={estErr ? [estErr] : []} />
              </>
            )}
          </>
        )}

        {step === 4 && (
          <>
            <label className="choice"><input type="radio" checked={cfg.compression === "none"} onChange={() => set({ compression: "none" })} /> <b>None</b> — fastest; the archive is as large as the data read (zero-filled chunks are still not stored).</label>
            <label className="choice"><input type="radio" checked={cfg.compression === "lz4"} onChange={() => set({ compression: "lz4" })} /> <b>LZ4</b> — very fast, moderate savings.</label>
            <label className="choice"><input type="radio" checked={cfg.compression === "zstd"} onChange={() => set({ compression: "zstd" })} /> <b>Zstandard</b> (recommended) — good savings at good speed.</label>
            <label className="choice"><input type="radio" checked={cfg.compression === "zstd-high"} onChange={() => set({ compression: "zstd-high" })} /> <b>Zstandard high</b> (level 19) — smallest archive, much slower.</label>
            {advanced && cfg.compression === "zstd" && (
              <label>Zstandard level (1–22) <input type="number" min={1} max={22} value={cfg.zstdLevel} onChange={(e) => set({ zstdLevel: Number(e.target.value) })} /></label>
            )}
            <small>Chunks that look random (already compressed or encrypted data) are stored as they are. Use the benchmark in Performance to measure each setting on this computer.</small>
          </>
        )}

        {step === 5 && (
          <>
            <label className="choice"><input type="checkbox" checked={cfg.encrypt} onChange={(e) => set({ encrypt: e.target.checked })} /> <b>Encrypt the archive</b></label>
            {!cfg.encrypt && <p className="sev-error">⚠ Without encryption, anyone who gets the archive file can read every file in it.</p>}
            {cfg.encrypt && (
              <>
                <p className="sev-info">The password is stretched with Argon2id (256 MiB of memory, 3 passes) into a key that wraps the archive key; data is sealed with XChaCha20-Poly1305. The password is never stored or logged. If you lose it and the recovery key, the data cannot be recovered by anyone.</p>
                <div className="row">
                  <label>Password <input type={showPw ? "text" : "password"} value={password} autoComplete="new-password" onChange={(e) => { setPassword(e.target.value); setStarted(false); }} /></label>
                  <label>Again <input type={showPw ? "text" : "password"} value={confirmPw} autoComplete="new-password" onChange={(e) => setConfirmPw(e.target.value)} /></label>
                  <label><input type="checkbox" checked={showPw} onChange={(e) => setShowPw(e.target.checked)} /> Show</label>
                </div>
                {password && (
                  <div className="strength">
                    <PixelBar value={Math.min(100, strength.score)} label="Password strength"
                      color={strength.score < 40 ? "--crit" : strength.score < 60 ? "--warn" : undefined} />
                    <small>{strength.label} (about {strength.score} bits)</small>
                  </div>
                )}
                <label className="choice"><input type="checkbox" checked={cfg.useRecoveryKey} onChange={(e) => set({ useRecoveryKey: e.target.checked })} /> Add a recovery key: a second way to unlock the archive if the password is forgotten.</label>
                {cfg.useRecoveryKey && recoveryKey && (
                  <div className="card recovery-key">
                    <code>{recoveryKey}</code>
                    <div className="row">
                      <button onClick={saveKey}>Save to a file…</button>
                      <button onClick={copyKey}>Copy</button>
                      <button onClick={() => { setRecoveryKey(""); setKeySaved(false); }}>New key</button>
                      {keySaved && <span className="badge">kept</span>}
                    </div>
                    <small>Shown only now. Keep it somewhere other than the archive's disk.</small>
                  </div>
                )}
              </>
            )}
          </>
        )}

        {step === 6 && (
          <>
            <div className="row">
              <label>Folder <input value={cfg.folder} onChange={(e) => set({ folder: e.target.value })} size={40} /></label>
              <button onClick={() => pickFolder("folder")}>Browse…</button>
            </div>
            <div className="row">
              <label>Archive name <input value={cfg.name} onChange={(e) => set({ name: e.target.value })} size={36} /></label>
              <label>Split into parts of{" "}
                <select value={splitIsCustom ? -1 : cfg.splitMb} onChange={(e) => {
                  const mb = Number(e.target.value);
                  setCustomSplit(mb < 0);
                  set({ splitMb: mb < 0 ? cfg.splitMb || 2000 : mb });
                }}>
                  <option value={0}>one file</option>
                  <option value={650}>650 MB</option>
                  <option value={4000}>4000 MB (FAT32)</option>
                  <option value={4096}>4096 MB</option>
                  <option value={25000}>25000 MB</option>
                  <option value={-1}>custom…</option>
                </select>
              </label>
              {/* An empty box is -1, not 0: 0 would quietly mean one file. */}
              {splitIsCustom && (
                <label>Part size (MB, at least 64){" "}
                  <input type="number" min={64} step={1} autoFocus value={cfg.splitMb > 0 ? cfg.splitMb : ""}
                    onChange={(e) => set({ splitMb: Math.floor(Number(e.target.value)) || -1 })} />
                </label>
              )}
            </div>
            <label>Description <input value={cfg.description} onChange={(e) => set({ description: e.target.value })} size={60} /></label>
            <label>Tags (comma-separated) <input value={cfg.tags} onChange={(e) => set({ tags: e.target.value })} size={40} /></label>
            {dest && (
              <p>
                {dest.free !== null && `${mb(dest.free)} free`}{dest.fs && ` on ${dest.fs}`}{dest.disk !== null && ` (disk ${dest.disk})`}
                {est && ` · up to ${mb(est.bytes)} to read before compression`}
              </p>
            )}
            <Issues errors={[]} warnings={dest?.warnings ?? []} />
          </>
        )}

        {step === 7 && (
          <>
            {(["auto", "max", "balanced", "low", "custom"] as const).map((m) => (
              <label key={m} className="choice"><input type="radio" checked={cfg.perfMode === m} onChange={() => set({ perfMode: m })} /> <b>{{ auto: "Automatic", max: "Maximum speed", balanced: "Balanced", low: "Low impact (background priority)", custom: "Custom" }[m]}</b></label>
            ))}
            {cfg.perfMode === "custom" && (
              <div className="row">
                <label>Chunk MB <select value={cfg.custom.chunkMb} onChange={(e) => set({ custom: { ...cfg.custom, chunkMb: Number(e.target.value) } })}>{[1, 2, 4, 8, 16, 32, 64].map((n) => <option key={n}>{n}</option>)}</select></label>
                <label>Workers <input type="number" min={1} max={64} value={cfg.custom.workers} onChange={(e) => set({ custom: { ...cfg.custom, workers: Number(e.target.value) } })} /></label>
                <label>Readers <input type="number" min={1} max={16} value={cfg.custom.readers} onChange={(e) => set({ custom: { ...cfg.custom, readers: Number(e.target.value) } })} /></label>
                <label>Window <input type="number" min={2} max={1024} value={cfg.custom.window} onChange={(e) => set({ custom: { ...cfg.custom, window: Number(e.target.value) } })} /></label>
                <label><input type="checkbox" checked={cfg.custom.background} onChange={(e) => set({ custom: { ...cfg.custom, background: e.target.checked } })} /> Background priority</label>
              </div>
            )}
            <label>Unreadable sectors{" "}
              <select value={cfg.onError} onChange={(e) => set({ onError: e.target.value as Config["onError"] })}>
                <option value="stop">stop the backup</option>
                <option value="skip">store zeros and list them in the archive</option>
              </select>
            </label>
            {est?.perf && <p className="sev-info">These settings: {est.perf.workers} workers, {est.perf.readers} readers, {est.perf.chunk_size >> 20} MiB chunks, about {mb(est.memory)} of memory.</p>}
            <div className="row">
              <button onClick={runBench} disabled={benchBusy}>{benchBusy ? "Measuring…" : "Run benchmark"}</button>
              <small>Reads up to 256 MiB from the source disk (read only){cfg.folder ? " and writes a temporary file in the destination folder, deleted afterwards" : ""}. About 30–60 seconds.</small>
            </div>
            {benchErr && <p className="sev-error">{benchErr}</p>}
            {bench && (
              <table className="plan-table">
                <thead><tr><th>Measured on this computer</th><th>MB/s</th><th>Size reduction</th><th></th></tr></thead>
                <tbody>{bench.map((b) => <tr key={b.name}><td>{b.name}</td><td>{b.mb_s > 0 ? b.mb_s.toFixed(0) : "—"}</td><td>{b.ratio !== null ? `${b.ratio.toFixed(2)}×` : ""}</td><td><small>{b.note}</small></td></tr>)}</tbody>
              </table>
            )}
          </>
        )}

        {step === 8 && (
          <>
            {([
              ["none", "None", "The archive is written and closed; nothing is read back. It cannot be restored to a disk until Archives → Check every chunk passes."],
              ["structure", "Structure", "Every record's checksum, the records' root hash and the trailer (and, when encrypted, their authentication). Not enough to restore to a disk: check every chunk first."],
              ["chunks", "Every chunk", "Structure, plus every chunk authenticated, decompressed and matched against its content hash."],
              ["readback", "Read-back", "Every chunk, plus each chunk compared with the source read again while the snapshot or lock still holds it."],
            ] as const).map(([v, t, why]) => (
              <label key={v} className="choice"><input type="radio" checked={cfg.verify === v} onChange={() => set({ verify: v })} /> <b>{t}</b> — {why}</label>
            ))}
            <label className="choice"><input type="checkbox" checked={cfg.restoreTest} onChange={(e) => set({ restoreTest: e.target.checked })} /> <b>Restore test</b> — {cfg.kind === "files" ? "extract every file to a temporary folder, then delete it." : "restore into a temporary virtual disk, check its partition table and file systems, then delete it."}</label>
            {cfg.restoreTest && (
              <div className="row">
                <label>Folder for the temporary {cfg.kind === "files" ? "copy" : "virtual disk"} <input value={cfg.restoreTestFolder} onChange={(e) => set({ restoreTestFolder: e.target.value })} size={40} /></label>
                <button onClick={() => pickFolder("restoreTestFolder")}>Browse…</button>
              </div>
            )}
            <p className="sev-info">None of these proves a restored Windows will start: booting is not tested, and the result never says "bootable".</p>
          </>
        )}

        {step === 9 && (
          <>
            <table className="plan-table">
              <tbody>
                <tr><th>Source</th><td>{cfg.kind === "files" ? `${cfg.files.length} file/folder selection(s)` : disk ? `${diskName(disk)} — ${cfg.wholeDisk ? `whole disk${cfg.excluded.length ? `, ${cfg.excluded.length} partition(s) left out` : ""}` : `${cfg.parts.length} partition(s)`}` : "none"}</td></tr>
                {est && <tr><th>Data to read</th><td>{mb(est.bytes)}{cfg.kind === "files" && ` in ${est.files} files`}</td></tr>}
                {cfg.kind === "disk" && <tr><th>Capture</th><td>{{ auto: "automatic", used: "used space only", every: "every sector" }[cfg.method]}{cfg.rawAllowed ? "; unreadable file systems sector by sector" : ""}</td></tr>}
                <tr><th>Live or offline</th><td>{cfg.kind === "disk" ? cfg.live : cfg.filesLive}{cfg.forceDismount && <b className="sev-error"> · volumes held open will be force-unmounted</b>}</td></tr>
                {est && est.volumes.length > 0 && <tr><th>Consistency</th><td>{est.volumes.map((v) => `${v.letter ? v.letter + ":" : mb(v.offset)} ${v.consistency}`).join("; ")}</td></tr>}
                <tr><th>Compression</th><td>{cfg.compression === "zstd" ? `Zstandard level ${cfg.zstdLevel}` : cfg.compression}</td></tr>
                <tr><th>Encryption</th><td>{cfg.encrypt ? `XChaCha20-Poly1305, Argon2id password${cfg.useRecoveryKey ? " + recovery key" : ""}` : <b className="sev-error">none — anyone with the file can read it</b>}</td></tr>
                <tr><th>Archive</th><td>{joinPath(cfg.folder, cfg.name)}{cfg.splitMb ? `, parts of ${cfg.splitMb} MB` : ""}</td></tr>
                {cfg.description && <tr><th>Description</th><td>{cfg.description}</td></tr>}
                <tr><th>Performance</th><td>{cfg.perfMode}; unreadable sectors: {cfg.onError === "stop" ? "stop" : "zeros, listed"}</td></tr>
                <tr><th>Verification</th><td>{cfg.verify}{cfg.restoreTest ? " + restore test" : ""}</td></tr>
              </tbody>
            </table>
            {started ? (
              <p>The backup has started; its progress is shown below.{cfg.encrypt && " The password was cleared from this screen; to run this backup again, enter it again under Encryption."}</p>
            ) : (
              <>
                <Issues errors={blockers} warnings={[...openWarning, ...(dest?.warnings ?? []), ...(est?.limitations ?? [])]} />
                <label className="choice"><input type="checkbox" checked={confirmed} onChange={(e) => setConfirmed(e.target.checked)} /> I have checked the source, destination and settings above.</label>
                <div className="row">
                  <button className="primary" disabled={!confirmed || blockers.length > 0 || running} onClick={start}>Start backup</button>
                </div>
              </>
            )}
            {startErr && <p className="sev-error">{startErr}</p>}
          </>
        )}

        {step !== 9 && <Issues errors={step === 2 && estErr ? [] : problems(step)} />}
        <div className="row spread">
          <button disabled={step === visible[0]} onClick={() => go(-1)}>Back</button>
          {step !== 9 && <button disabled={problems(step).length > 0} onClick={() => go(1)}>Next</button>}
        </div>
      </fieldset>

      <JobPanel job={job} kinds={["backup"]} />
      {result && (
        <div className="card">
          <b>Backup finished</b>
          <p>{(result.paths as string[]).join(", ")}</p>
          <table className="plan-table">
            <tbody>
              <tr><th>Read</th><td>{mb(result.results.original_bytes)} in {result.results.chunks} chunks ({result.results.zero_chunks} empty)</td></tr>
              <tr><th>Stored</th><td>{mb(result.results.stored_bytes)} ({result.results.original_bytes ? ((result.results.stored_bytes / result.results.original_bytes) * 100).toFixed(0) : 0}%)</td></tr>
              <tr><th>Time</th><td>{secs(result.results.elapsed_ms)} · CPU {result.results.cpu_percent.toFixed(0)}% · peak memory {mb(result.results.peak_memory)}</td></tr>
              {result.results.unreadable.length > 0 && <tr><th>Unreadable</th><td className="sev-warning">{result.results.unreadable.length} range(s) stored as zeros</td></tr>}
              {(result.results.consistency as string[]).map((c, i) => <tr key={i}><th>{i === 0 ? "Consistency" : ""}</th><td>{c}</td></tr>)}
            </tbody>
          </table>
          <b>Verification</b>
          <Verification v={result.verification} />
          {result.restore_test && <><b>Restore test</b><p>{result.restore_test.level}</p></>}
        </div>
      )}

      {resumeOf && (
        <Popup onClose={() => setResumeOf(null)} close="Cancel">
          <h3>Continue the backup</h3>
          <p>{resumeOf.request?.destination}</p>
          <p className="sev-info">If the archive is encrypted, enter its password. The source must be unchanged; the plan is checked before anything is written.</p>
          <label>Password <input type="password" value={resumePw} onChange={(e) => setResumePw(e.target.value)} /></label>
          <div className="row"><button className="primary" onClick={resume}>Continue</button></div>
        </Popup>
      )}
    </section>
  );
}
