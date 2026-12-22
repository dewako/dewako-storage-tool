// The backup wizard's settings, the request sent to the engine, and the checks each
// step must pass before the next. Pure functions, tested in tests/backupPlan.test.ts.

export type Method = "auto" | "used" | "every";
export type Live = "auto" | "vss" | "offline";
export type CompressionChoice = "none" | "lz4" | "zstd" | "zstd-high";
export type PerfMode = "auto" | "max" | "balanced" | "low" | "custom";
export type VerifyLevel = "none" | "structure" | "chunks" | "readback";

export type Config = {
  kind: "disk" | "files";
  disk: number | null;
  diskId: string;
  wholeDisk: boolean;
  /** Partition offsets: picked (partition backup) or left out (whole disk). */
  parts: number[];
  excluded: number[];
  files: string[];
  filesLive: "auto" | "vss" | "none";
  method: Method;
  rawAllowed: boolean;
  live: Live;
  forceDismount: boolean;
  compression: CompressionChoice;
  zstdLevel: number;
  encrypt: boolean;
  useRecoveryKey: boolean;
  folder: string;
  name: string;
  splitMb: number;
  description: string;
  tags: string;
  perfMode: PerfMode;
  custom: { chunkMb: number; workers: number; readers: number; window: number; background: boolean };
  onError: "skip" | "stop";
  verify: VerifyLevel;
  restoreTest: boolean;
  restoreTestFolder: string;
};

export const STEPS = [
  "Source", "Capture method", "File systems", "Live or offline", "Compression",
  "Encryption", "Destination", "Performance", "Verification", "Review",
] as const;

export function defaultName(d: Date): string {
  const p = (n: number) => String(n).padStart(2, "0");
  return `Dewako_Backup_${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())}.dsb`;
}

/** What the Settings tab lets a new backup start with. */
export type BackupPrefs = Partial<Pick<Config, "compression" | "verify" | "splitMb" | "encrypt" | "folder" | "perfMode" | "custom">>;

export function defaults(today: Date, prefs: BackupPrefs = {}): Config {
  return {
    kind: "disk", disk: null, diskId: "", wholeDisk: true, parts: [], excluded: [], files: [], filesLive: "auto",
    method: "auto", rawAllowed: true, live: "auto", forceDismount: false,
    compression: "zstd", zstdLevel: 3, encrypt: true, useRecoveryKey: true,
    folder: "", name: defaultName(today), splitMb: 0, description: "", tags: "",
    perfMode: "auto", custom: { chunkMb: 4, workers: 4, readers: 2, window: 16, background: false }, onError: "stop",
    verify: "chunks", restoreTest: false, restoreTestFolder: "",
    ...prefs,
  };
}

export function compressionOf(c: Config) {
  switch (c.compression) {
    case "none": return { algorithm: "none", level: 0, skip_random: true };
    case "lz4": return { algorithm: "lz4", level: 0, skip_random: true };
    case "zstd": return { algorithm: "zstd", level: c.zstdLevel, skip_random: true };
    case "zstd-high": return { algorithm: "zstd", level: 19, skip_random: true };
  }
}

export function joinPath(folder: string, name: string): string {
  if (!folder) return name;
  return /[\\/]$/.test(folder) ? folder + name : `${folder}\\${name}`;
}

export function sourceOf(c: Config) {
  if (c.kind !== "disk" || c.disk === null) return null;
  return {
    disk: c.disk, disk_id: c.diskId, whole_disk: c.wholeDisk,
    parts: c.wholeDisk ? [] : c.parts, excluded: c.wholeDisk ? c.excluded : [],
    method: c.method, raw_allowed: c.rawAllowed, live: c.live, force_dismount: c.forceDismount,
  };
}

export function perfOf(c: Config) {
  if (c.perfMode !== "custom") return null;
  return {
    chunk_size: c.custom.chunkMb * 1048576, workers: c.custom.workers, readers: c.custom.readers,
    window: c.custom.window, background: c.custom.background, on_error: c.onError,
  };
}

/** The engine's BackupRequest. Secrets are added only at the moment of starting. */
export function requestOf(c: Config, secrets: { password?: string; recoveryKey?: string } = {}) {
  return {
    kind: c.kind,
    source: sourceOf(c),
    files: c.kind === "files" ? c.files : [],
    files_live: c.filesLive,
    destination: joinPath(c.folder, c.name),
    split_mb: c.splitMb,
    description: c.description.trim(),
    tags: c.tags.split(",").map((t) => t.trim()).filter(Boolean),
    compression: compressionOf(c),
    password: c.encrypt ? secrets.password ?? null : null,
    recovery_key: c.encrypt && c.useRecoveryKey ? secrets.recoveryKey ?? null : null,
    perf_mode: c.perfMode,
    perf: perfOf(c),
    on_error: c.onError,
    verify: c.verify,
    restore_test: c.restoreTest,
    restore_test_folder: c.restoreTest ? c.restoreTestFolder || null : null,
  };
}

/** What stops the wizard leaving a step. Empty means it may go on. */
export function stepProblems(
  step: number,
  c: Config,
  s: { password: string; confirm: string; strength: number; keySaved: boolean; destErrors: string[]; estimateOk: boolean },
): string[] {
  const out: string[] = [];
  switch (step) {
    case 0:
      if (c.kind === "disk" && c.disk === null) out.push("Choose the disk to back up.");
      if (c.kind === "disk" && !c.wholeDisk && c.parts.length === 0) out.push("Choose at least one partition.");
      if (c.kind === "files" && c.files.length === 0) out.push("Add at least one file or folder.");
      break;
    case 2:
      if (c.kind === "disk" && !s.estimateOk) out.push("The source could not be read with these settings; see the messages above.");
      break;
    case 4:
      if (c.compression === "zstd" && !(c.zstdLevel >= 1 && c.zstdLevel <= 22)) out.push("The Zstandard level must be between 1 and 22.");
      break;
    case 5:
      if (c.encrypt) {
        if (s.password.length < 8) out.push("Use a password of at least 8 characters.");
        if (s.password !== s.confirm) out.push("The two passwords differ.");
        if (s.strength < 40 && s.password.length >= 8) out.push("This password is weak. Make it longer or less predictable.");
        if (c.useRecoveryKey && !s.keySaved) out.push("Save or copy the recovery key first: it is shown only now.");
      }
      break;
    case 6:
      if (!c.folder) out.push("Choose the folder for the archive.");
      if (!/\.dsb$/i.test(c.name)) out.push("The archive name must end in .dsb.");
      if (/[<>:"/\\|?*]/.test(c.name)) out.push("The name contains characters Windows does not allow.");
      if (c.splitMb !== 0 && c.splitMb < 64) out.push("Enter a part size of at least 64 MB, or choose one file.");
      out.push(...s.destErrors);
      break;
    case 7:
      if (c.perfMode === "custom") {
        const k = c.custom;
        if (![1, 2, 4, 8, 16, 32, 64].includes(k.chunkMb)) out.push("The chunk size must be 1, 2, 4, 8, 16, 32 or 64 MB.");
        if (k.workers < 1 || k.workers > 64) out.push("Workers must be between 1 and 64.");
        if (k.readers < 1 || k.readers > 16) out.push("Readers must be between 1 and 16.");
        if (k.window <= k.workers || k.window > 1024) out.push("The window must be larger than the number of workers, and at most 1024.");
      }
      break;
    case 8:
      if (c.restoreTest && c.kind === "disk" && !c.restoreTestFolder) out.push("Choose a folder for the restore test's temporary virtual disk.");
      break;
  }
  return out;
}

/** A configuration as saved under a name: everything but secrets and one-time choices. */
export function savable(c: Config): Config {
  return { ...c, forceDismount: false };
}

export function loadConfig(raw: unknown, today: Date): Config | null {
  if (!raw || typeof raw !== "object") return null;
  const base = defaults(today);
  const r = raw as Record<string, unknown>;
  const out: Record<string, unknown> = { ...base };
  for (const k of Object.keys(base) as (keyof Config)[]) {
    if (k in r && typeof r[k] === typeof base[k]) out[k] = r[k];
    if (k === "disk" && (typeof r.disk === "number" || r.disk === null)) out.disk = r.disk;
  }
  const c = out as Config;
  // A saved name with an old date gets today's date.
  if (/^Dewako_Backup_\d{4}-\d{2}-\d{2}\.dsb$/.test(c.name)) c.name = defaultName(today);
  c.forceDismount = false;
  return c;
}
