import { useState } from "react";
import { currentSettings, needsGate } from "./settings";

/**
 * The extra checks the Settings tab can ask for before a partition change: the disk's number
 * typed, and a tick that it is backed up. `needed` says whether any is on; `ready` whether all are met.
 */
export function useSafetyGate(disk: number) {
  const s = currentSettings();
  const [typed, setTyped] = useState("");
  const [backedUp, setBackedUp] = useState(false);
  const ready = (!s.typeToConfirm || typed.trim() === String(disk)) && (!s.backupReminder || backedUp);
  const view = needsGate(s) ? (
    <div className="column">
      {s.backupReminder && (
        <label className="check">
          <input type="checkbox" checked={backedUp} onChange={(e) => setBackedUp(e.currentTarget.checked)} />
          I have a current backup of this disk.
        </label>
      )}
      {s.typeToConfirm && (
        <label>
          Type the disk number ({disk}) to continue
          <input type="text" inputMode="numeric" value={typed} onChange={(e) => setTyped(e.currentTarget.value)} autoComplete="off" />
        </label>
      )}
    </div>
  ) : null;
  return { needed: needsGate(s), ready, view };
}
