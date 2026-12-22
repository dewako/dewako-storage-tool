/** What the user chose for one drive in Settings. Kept by the drive's serial number. */
export type DriveOption = { nickname?: string; hidden?: boolean; mute?: boolean };
export type DriveOptions = Record<string, DriveOption>;

/** Which drive a choice belongs to: its serial number, else the name Windows gives it. */
export const driveKey = (d: { serial?: string; adapter?: string; name: string }) => d.serial || d.adapter || d.name;

/** Options from what was stored or imported: only known fields of the right type survive. */
export function readDriveOptions(raw: unknown): DriveOptions {
  const out: DriveOptions = {};
  if (!raw || typeof raw !== "object") return out;
  for (const [key, value] of Object.entries(raw as Record<string, unknown>)) {
    if (!value || typeof value !== "object" || key.length > 200) continue;
    const v = value as Record<string, unknown>;
    const option: DriveOption = {};
    if (typeof v.nickname === "string" && v.nickname.trim()) option.nickname = v.nickname.trim().slice(0, 80);
    if (v.hidden === true) option.hidden = true;
    if (v.mute === true) option.mute = true;
    if (Object.keys(option).length) out[key] = option;
  }
  return out;
}

/** The options with one drive's choice changed; a drive with nothing chosen is dropped. */
export function withOption(options: DriveOptions, key: string, patch: Partial<DriveOption>): DriveOptions {
  return readDriveOptions({ ...options, [key]: { ...options[key], ...patch } });
}
