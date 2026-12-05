/** Which disks can receive a sector copy. The Rust side checks all of this again. */
export type Disk = {
  number: number; id: string; model: string; size: number; system: boolean; readonly: boolean; sector: number;
};

/** Why `disk` cannot receive a copy of `source`, or "" when it can. */
export function unsuitable(source: Disk | undefined, disk: Disk): string {
  if (!source) return "The source drive was not found.";
  if (disk.number === source.number) return "This is the source drive.";
  if (disk.system) return "Holds Windows, so it is locked.";
  if (disk.readonly) return "Read-only.";
  if (disk.sector !== source.sector) return `Different sector size (${disk.sector} bytes).`;
  if (disk.size < source.size) return "Smaller than the source.";
  return "";
}
