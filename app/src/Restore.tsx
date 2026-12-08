// The restore wizard: archive → what to restore → destination → plan → typed
// confirmation → progress → verification. The engine re-checks every safety rule
// before writing; this screen shows what it found.
import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import {
  ArchiveInfo, Disk, Issues, JobPanel, Popup, Verification, diskName, errText, mb, useJob, when,
} from "./backupShared";

type ScopeKind = "disk" | "partitions" | "layout-only";
type Mapping = { part: number; dest_offset: number; dest_length: number };
type PlanView = {
  bytes: number; chunks: number; warnings: string[]; patches: string[]; finish_table: boolean;
  target_model: string; target_size: number; target_sector: number; overwritten: string[]; confirm: string;
};

const STEP_NAMES = ["Archive", "What to restore", "Destination", "Plan and confirm"];

export default function Restore({ initialArchive = "" }: { initialArchive?: string }) {
  const [step, setStep] = useState(0);
  const [path, setPath] = useState(initialArchive);
  const [info, setInfo] = useState<ArchiveInfo | null>(null);
  const [err, setErr] = useState("");
  const [busy, setBusy] = useState(false);
  const [secret, setSecret] = useState("");
  const [secretKind, setSecretKind] = useState<"password" | "recovery">("password");
  const [scope, setScope] = useState<ScopeKind>("disk");
  const [newIdentity, setNewIdentity] = useState(true);
  const [targets, setTargets] = useState<Disk[]>([]);
  const [target, setTarget] = useState<Disk | null>(null);
  const [map, setMap] = useState<Record<number, number | null>>({});
  const [verify, setVerify] = useState(true);
  const [letters, setLetters] = useState(true);
  const [plan, setPlan] = useState<PlanView | null>(null);
  const [planErr, setPlanErr] = useState("");
  const [typed, setTyped] = useState("");
  const [sure, setSure] = useState(false);
  const [startErr, setStartErr] = useState("");
  const [interrupted, setInterrupted] = useState<any[]>([]);
  const [resumeOf, setResumeOf] = useState<any | null>(null);
  const [resumeTyped, setResumeTyped] = useState("");
  const job = useJob(() => { loadInterrupted(); if (path) loadTargets(path); });
  const running = !!job?.running;

  const loadInterrupted = () => invoke<any[]>("backup_interrupted").then((l) => setInterrupted(l.filter((j) => j.kind === "restore"))).catch(() => {});
  const loadTargets = (p: string) => invoke<Disk[]>("restore_targets", { archive: p }).then((t) => {
    setTargets(t);
    setTarget((cur) => (cur ? t.find((d) => d.number === cur.number && d.id === cur.id) ?? null : null));
  }).catch((e) => setErr(errText(e)));
  useEffect(() => { loadInterrupted(); }, []);

  const load = async (p: string) => {
    setBusy(true); setErr(""); setInfo(null); setPlan(null); setTarget(null); setMap({});
    try {
      const i = await invoke<ArchiveInfo>("archive_open", { path: p });
      setInfo(i); setPath(p);
      setScope(i.manifest?.kind === "partitions" ? "partitions" : "disk");
      loadTargets(p);
    } catch (e) { setErr(errText(e)); }
    finally { setBusy(false); }
  };
  useEffect(() => { if (initialArchive) { load(initialArchive); setStep(0); } }, [initialArchive]);

  const pick = async () => {
    const p = await open({ title: "Choose the archive to restore", filters: [{ name: "DSB archive", extensions: ["dsb"] }] });
    if (typeof p === "string") load(p);
  };
  const unlock = async () => {
    setBusy(true); setErr("");
    try {
      const i = await invoke<ArchiveInfo>("archive_unlock", { path, secret, kind: secretKind });
      setInfo(i); setSecret("");
      setScope(i.manifest?.kind === "partitions" ? "partitions" : "disk");
    }
    catch (e) { setErr(errText(e)); }
    finally { setBusy(false); }
  };

  const m = info?.manifest;
  const parts = (m?.partitions ?? []).filter((p) => p.method !== "excluded");
  const mapping: Mapping[] = target
    ? Object.entries(map).flatMap(([k, off]) => {
      if (off === null || off === undefined) return [];
      const d = target.partitions.find((x) => x.offset === off);
      return d ? [{ part: Number(k), dest_offset: d.offset, dest_length: d.size }] : [];
    })
    : [];
  const request = target && info ? {
    archive: path,
    scope: scope === "partitions" ? { scope, map: mapping } : { scope, new_identity: newIdentity },
    target: target.number,
    target_id: target.id,
    verify,
    assign_letters: letters,
  } : null;

  const archiveProblems = [
    ...(!info ? ["Open an archive."] : []),
    ...(info && info.completeness !== "complete" ? ["Only a complete archive can be restored."] : []),
    ...(info && info.encrypted && !info.unlocked ? ["Unlock the archive first."] : []),
    ...(m && m.kind === "files" ? ["This archive holds files: extract them from the Archives screen."] : []),
  ];
  const destProblems = [
    ...(!target ? ["Choose the destination disk."] : []),
    ...(scope === "partitions" && mapping.length === 0 ? ["Choose a destination partition for at least one archived partition."] : []),
    ...(scope === "partitions" && new Set(mapping.map((x) => x.dest_offset)).size !== mapping.length ? ["Two archived partitions are going to the same destination partition."] : []),
  ];

  const makePlan = async () => {
    if (!request) return;
    setPlan(null); setPlanErr(""); setTyped(""); setSure(false);
    try { setPlan(await invoke<PlanView>("restore_plan", { request })); } catch (e) { setPlanErr(errText(e)); }
  };
  useEffect(() => { if (step === 3) makePlan(); }, [step]);

  const start = async () => {
    setStartErr("");
    try { await invoke("restore_start", { request, confirm: typed }); setTyped(""); setSure(false); }
    catch (e) { setStartErr(errText(e)); }
  };
  const resume = async () => {
    try { await invoke("restore_resume", { id: resumeOf.id }); setResumeOf(null); setResumeTyped(""); }
    catch (e) { setErr(errText(e)); setResumeOf(null); }
  };
  const forget = async (id: string) => {
    try { await invoke("backup_forget", { id, deletePartial: false }); loadInterrupted(); } catch (e) { setErr(errText(e)); }
  };

  const canGo = [archiveProblems.length === 0, true, destProblems.length === 0, false];
  const result = job?.kind === "restore" && job.finished ? job.result : null;
  const resumePhrase = resumeOf ? (resumeOf.request?.scope?.scope === "partitions" ? "OVERWRITE" : "ERASE") + ` DISK ${resumeOf.request?.target}` : "";

  return (
    <section className="restore">
      <h2>Restore</h2>
      <p className="sev-info">Writes an archive back to a disk. The destination is checked again just before writing; disks holding Windows, the archive itself, or read-only disks cannot be chosen. Nothing is written until you type the confirmation.</p>
      {err && <p className="sev-error">{err}</p>}

      {interrupted.length > 0 && (
        <div className="card">
          <b>Interrupted restores</b>
          <ul className="plan-queue">
            {interrupted.map((j) => (
              <li key={j.id}>
                <div className="row spread">
                  <span>{j.request?.archive?.split(/[\\/]/).pop()} → disk {j.request?.target} ({j.target_model}) · started {when(j.created)} · {j.chunks_done} chunks written</span>
                  <span className="row">
                    <button disabled={running} onClick={() => setResumeOf(j)}>Continue</button>
                    <button disabled={running} onClick={() => forget(j.id)}>Forget</button>
                  </span>
                </div>
              </li>
            ))}
          </ul>
          <small>An interrupted restore leaves the destination unusable until it is finished. Continuing first reads back what was written and compares it; if the archive or the disk changed, it refuses and the restore must start again.</small>
        </div>
      )}

      <ol className="steps">
        {STEP_NAMES.map((s, i) => (
          <li key={s}><button className={i === step ? "on" : ""} disabled={running || (i > 0 && !canGo.slice(0, i).every(Boolean))} onClick={() => setStep(i)}>{i + 1}. {s}</button></li>
        ))}
      </ol>

      <fieldset className="card wizard" disabled={running}>
        <legend>{STEP_NAMES[step]}</legend>

        {step === 0 && (
          <>
            <div className="row"><button onClick={pick}>Choose archive…</button>{path && <code>{path}</code>}</div>
            {busy && <p className="sev-info">Reading…</p>}
            {info && (
              <p>
                <span className={info.completeness === "complete" ? "badge" : "badge danger"}>{info.completeness}</span>{" "}
                DSB {info.version}, created {when(info.created)}, {mb(info.size)}{m ? ` — ${m.kind} of ${m.source.model} (${mb(m.source.size)}, ${m.source.style})` : ""}{m?.description ? ` — ${m.description}` : ""}
              </p>
            )}
            {info?.encrypted && !info.unlocked && (
              <div className="row">
                <div className="switch">
                  <button className={secretKind === "password" ? "on" : ""} onClick={() => setSecretKind("password")}>Password</button>
                  <button className={secretKind === "recovery" ? "on" : ""} onClick={() => setSecretKind("recovery")}>Recovery key</button>
                </div>
                <input type="password" value={secret} onChange={(e) => setSecret(e.target.value)} onKeyDown={(e) => e.key === "Enter" && secret && unlock()} />
                <button className="primary" disabled={!secret || busy} onClick={unlock}>Unlock</button>
              </div>
            )}
            {info && <Issues errors={[...info.problems, ...archiveProblems.filter((p) => p !== "Open an archive.")]} warnings={info.notes.filter((n) => !n.includes("not encrypted"))} />}
          </>
        )}

        {step === 1 && m && (
          <>
            <label className="choice"><input type="radio" checked={scope === "disk"} onChange={() => setScope("disk")} disabled={m.kind !== "disk"} /> <b>The whole disk</b> — partition table, every partition and the boot areas, at the same positions. Everything on the destination disk is erased.{m.kind !== "disk" && " (This archive holds chosen partitions, not a whole disk.)"}</label>
            <label className="choice"><input type="radio" checked={scope === "partitions"} onChange={() => setScope("partitions")} /> <b>Partitions into existing partitions</b> — each chosen archived partition overwrites one partition of the destination, which must be large enough. Other partitions are left alone.</label>
            <label className="choice"><input type="radio" checked={scope === "layout-only"} onChange={() => setScope("layout-only")} disabled={m.kind !== "disk"} /> <b>Partition layout only</b> — the partition table and the areas outside partitions, no partition data. The partitions' old contents become unreachable.</label>
            {scope !== "partitions" && (
              <label className="choice"><input type="checkbox" checked={newIdentity} onChange={(e) => setNewIdentity(e.target.checked)} /> Give the restored disk a new identity (new disk signature or GUID, new partition GUIDs) so it can sit next to the original without Windows taking one offline.</label>
            )}
            <table className="plan-table">
              <thead><tr><th>#</th><th>Partition</th><th>File system</th><th>Size</th><th>In the archive</th></tr></thead>
              <tbody>{m.partitions.map((p) => <tr key={p.index}><td>{p.number}</td><td>{p.letter ? `${p.letter}: ` : ""}{p.label || p.name || p.kind}</td><td>{p.fs}</td><td>{mb(p.length)}</td><td>{p.method === "excluded" ? "left out (restored empty)" : p.method.replace(/-/g, " ")}</td></tr>)}</tbody>
            </table>
          </>
        )}

        {step === 2 && (
          <>
            <div className="row"><button onClick={() => loadTargets(path)}>Refresh disks</button></div>
            <div className="backup-disks">
              {targets.map((d) => (
                <label key={d.number} className={`card pick ${target?.number === d.number ? "on" : ""} ${d.blocked ? "blocked" : ""}`}>
                  <input type="radio" name="dst" disabled={!!d.blocked} checked={target?.number === d.number} onChange={() => { setTarget(d); setMap({}); }} />
                  <b>{diskName(d)}</b>
                  <small>{d.style} · {d.bus || "bus unknown"} · {d.sector}-byte sectors · {d.partitions.length} partitions{d.serial ? ` · serial ${d.serial}` : ""}</small>
                  {d.blocked && <span className="badge danger">{d.blocked}</span>}
                </label>
              ))}
            </div>
            {target && scope === "partitions" && (
              <table className="plan-table">
                <thead><tr><th>Archived partition</th><th>Goes into</th></tr></thead>
                <tbody>
                  {parts.map((p) => (
                    <tr key={p.index}>
                      <td>#{p.number} {p.label || p.kind} ({p.fs}, {mb(p.length)}{p.fs_size && p.fs_size < p.length ? `, file system ${mb(p.fs_size)}` : ""})</td>
                      <td>
                        <select value={map[p.index] ?? ""} onChange={(e) => setMap({ ...map, [p.index]: e.target.value === "" ? null : Number(e.target.value) })}>
                          <option value="">not restored</option>
                          {target.partitions.map((d) => (
                            <option key={d.offset} value={d.offset} disabled={d.locked || d.size < (p.fs_size || p.length)}>
                              #{d.number} {d.letter ? `${d.letter}: ` : ""}{d.label || d.fs || d.type} ({mb(d.size)}){d.locked ? " — in use by Windows" : d.size < (p.fs_size || p.length) ? " — too small" : ""}
                            </option>
                          ))}
                        </select>
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            )}
            <label className="choice"><input type="checkbox" checked={verify} onChange={(e) => setVerify(e.target.checked)} /> Verify after restoring: read back every written chunk and compare it, check the partition table, and validate each restored file system.</label>
            <label className="choice"><input type="checkbox" checked={letters} onChange={(e) => setLetters(e.target.checked)} /> Give the restored volumes free drive letters (Windows on this computer does not mount new volumes by itself).</label>
            <Issues errors={destProblems.filter((p) => p !== "Choose the destination disk." || targets.length > 0)} />
          </>
        )}

        {step === 3 && (
          <>
            {planErr && <p className="sev-error">{planErr}</p>}
            {!plan && !planErr && <p className="sev-info">Checking the destination and planning the restore…</p>}
            {plan && target && (
              <>
                <div className="card danger-zone">
                  <b>Destination: {diskName(target)}</b>
                  <p>{plan.target_model} · {mb(plan.target_size)} · {plan.target_sector}-byte sectors{target.serial ? ` · serial ${target.serial}` : ""}</p>
                  <b>Will be overwritten:</b>
                  <ul className="issues">{plan.overwritten.map((o) => <li key={o} className="sev-error">{o}</li>)}</ul>
                </div>
                <table className="plan-table">
                  <tbody>
                    <tr><th>Data to write</th><td>{mb(plan.bytes)} in {plan.chunks} chunks</td></tr>
                    <tr><th>Partition table</th><td>{plan.finish_table ? "written and fitted to this disk (backup GPT moved to the disk's end)" : scope === "partitions" ? "unchanged" : "written as archived"}</td></tr>
                    <tr><th>Verification</th><td>{verify ? "read-back, table and file systems" : "none (not recommended)"}</td></tr>
                  </tbody>
                </table>
                <Issues warnings={plan.warnings} notes={plan.patches} />
                <label className="choice"><input type="checkbox" checked={sure} onChange={(e) => setSure(e.target.checked)} /> I understand that what is listed above will be overwritten and cannot be recovered.</label>
                <label>Type <code>{plan.confirm}</code> to confirm <input value={typed} onChange={(e) => setTyped(e.target.value)} autoComplete="off" /></label>
                <div className="row">
                  <button onClick={makePlan}>Check again</button>
                  <button className="primary danger" disabled={!sure || typed.trim() !== plan.confirm || running} onClick={start}>Restore now</button>
                </div>
                {startErr && <p className="sev-error">{startErr}</p>}
              </>
            )}
          </>
        )}

        <div className="row spread">
          <button disabled={step === 0} onClick={() => setStep(step - 1)}>Back</button>
          {step < 3 && <button disabled={!canGo[step] || (step === 1 && !m)} onClick={() => setStep(step + 1)}>Next</button>}
        </div>
      </fieldset>

      <JobPanel job={job} kinds={["restore"]} />
      {result && (
        <div className="card">
          <b>Restore finished</b>
          <p>{mb(result.done.written)} written.</p>
          {(result.done.patched as string[] | undefined)?.map((p) => <p key={p} className="sev-info">{p}</p>)}
          <Issues warnings={result.warnings ?? []} />
          {result.verification ? <><b>Verification</b><Verification v={result.verification} /></> : <p className="sev-warning">Not verified.</p>}
          <small>A restored Windows disk is not tested for starting up; this result says what was compared and checked, nothing more.</small>
        </div>
      )}

      {resumeOf && (
        <Popup onClose={() => setResumeOf(null)} close="Cancel">
          <h3>Continue the restore</h3>
          <p>To disk {resumeOf.request?.target} ({resumeOf.target_model}) from {resumeOf.request?.archive}</p>
          <p className="sev-info">The destination is checked to be the same disk; what was already written is read back and compared before writing continues.</p>
          <label>Type <code>{resumePhrase}</code> <input value={resumeTyped} onChange={(e) => setResumeTyped(e.target.value)} autoComplete="off" /></label>
          <div className="row"><button className="primary danger" disabled={resumeTyped.trim() !== resumePhrase} onClick={resume}>Continue writing</button></div>
        </Popup>
      )}
    </section>
  );
}
