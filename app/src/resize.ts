/** The sizes, in MB, a partition can be dragged between. Windows has the final say. */
type Part = { offset: number; size: number; free: number | null; fs?: string };

const MB = 1048576;

export function resizeRange(part: Part, partitions: Part[], diskSize: number) {
  const next = Math.min(
    // The last MB of a disk holds the backup partition table.
    diskSize - MB,
    ...partitions.filter((p) => p.offset > part.offset).map((p) => p.offset),
  );
  const current = Math.floor(part.size / MB);
  const used = part.free == null ? part.size : part.size - part.free;
  return {
    // ReFS cannot shrink: it is only extended.
    min: part.fs === "ReFS" ? current : Math.min(current, Math.ceil(used / MB)),
    current,
    max: Math.max(current, Math.floor((next - part.offset) / MB)),
  };
}
