/** Which disks and partitions can receive a sector copy. The Rust side checks all of this again. */
export type Part = {
  number: number; offset: number; size: number; type: string; letter: string; label: string; fs: string;
  locked: boolean;
};
export type Disk = {
  number: number; id: string; model: string; size: number; system: boolean; readonly: boolean; sector: number;
  /** False when the disk did not answer within a few seconds. */
  responding?: boolean;
  /** Listed from its last answer, because it is answering slowly. */
  slow?: boolean;
  partitions?: Part[];
};

/** Why `disk` cannot receive a copy of `source`, or "" when it can. */
export function unsuitable(source: Disk | undefined, disk: Disk, mode = "exact"): string {
  if (!source) return "The source drive was not found.";
  if (source.responding === false) return "The source drive is not responding.";
  if (disk.number === source.number) return "This is the source drive.";
  if (disk.responding === false) return "Not responding.";
  if (disk.system) return "Holds Windows, so it is locked.";
  if (disk.readonly) return "Read-only.";
  if (disk.sector !== source.sector) return `${disk.sector}-byte sectors, not ${source.sector}.`;
  // Copying the used space only needs room for the partitions, and 1 MB for the tables.
  const needed = mode === "exact" ? source.size
    : Math.max(0, ...(source.partitions ?? []).map((p) => p.offset + p.size)) + 1048576;
  if (disk.size < Math.min(needed, source.size) || (mode === "exact" && disk.size < source.size)) {
    return mode === "exact" ? "Smaller than the source." : "Too small for the source's partitions.";
  }
  return "";
}

const ORDINARY = ["Basic", "IFS", "FAT32", "FAT32 XINT13", "XINT13"];

/** Why partition `target` on `disk` cannot receive a copy of `part` on `source`, or "". */
export function partitionUnsuitable(source: Disk | undefined, part: Part | undefined, disk: Disk, target: Part): string {
  if (!source || !part) return "Choose a source partition first.";
  if (disk.responding === false) return "Not responding.";
  if (disk.number === source.number && target.offset === part.offset) return "This is the source partition.";
  if (disk.system) return "On the Windows disk, so it is locked.";
  if (disk.readonly) return "Read-only.";
  if (target.locked || !ORDINARY.includes(target.type)) return `${target.type} partitions are protected.`;
  if (disk.sector > source.sector) return `${disk.sector}-byte sectors; the source has ${source.sector}.`;
  if (target.size < part.size) return "Smaller than the source partition.";
  return "";
}
