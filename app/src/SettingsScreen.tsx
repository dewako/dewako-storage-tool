import { useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import { ALERT_KINDS, DEFAULT_SETTINGS, Settings } from "./settings";

const POLL: [number, string][] = [[30, "30 seconds"], [60, "1 minute"], [300, "5 minutes"], [900, "15 minutes"], [0, "Only when I press Refresh"]];
const SPLITS = [0, 650, 4000, 25000];
const hours = Array.from({ length: 24 }, (_, h) => h);
const at = (h: number) => `${String(h).padStart(2, "0")}:00`;

/** Settings that apply while the app is open. They are kept on this computer. */
export default function SettingsScreen({ settings, onChange, theme, onTheme, onTest, dataFolder }: {
  settings: Settings;
  onChange: (s: Settings) => void;
  theme: string;
  onTheme: (t: string) => void;
  onTest: () => Promise<void>;
  dataFolder: string;
}) {
  const [message, setMessage] = useState("");
  const set = (patch: Partial<Settings>) => onChange({ ...settings, ...patch });
  const number = (label: string, key: "temperature" | "health" | "space", unit: string) => (
    <label>
      {label} ({unit})
      <input type="number" min="1" max="100" value={settings[key]}
        onChange={(e) => {
          const n = e.currentTarget.valueAsNumber;
          if (n >= 1 && n <= 100) set({ [key]: n });
        }} />
    </label>
  );
  const check = (label: string, key: "popups" | "quietOn" | "usbAuto" | "usbWide" | "reduceMotion" | "lockWindowsDisk" | "typeToConfirm" | "backupReminder" | "backupEncrypt" | "verifyRestore" | "verifyClone") => (
    <label className="check">
      <input type="checkbox" checked={settings[key]} onChange={(e) => set({ [key]: e.currentTarget.checked })} />
      {label}
    </label>
  );
  const raised = (kind: string) => !settings.mute?.includes(kind);

  return (
    <>
      <div className="card">
        <h2>Alert limits</h2>
        <div className="row">
          {number("Temperature at or above", "temperature", "°C")}
          {number("Health below", "health", "%")}
          {number("Volume full at or above", "space", "%")}
        </div>
        <h3>Raise an alert for</h3>
        <div className="column">
          {ALERT_KINDS.map(([kind, text]) => (
            <label className="check" key={kind}>
              <input type="checkbox" checked={raised(kind)}
                onChange={(e) => {
                  const rest = (settings.mute ?? []).filter((k) => k !== kind);
                  set({ mute: e.currentTarget.checked ? rest : [...rest, kind] });
                }} />
              {text}
            </label>
          ))}
        </div>
        <small>Alerts are checked only while this app is open. A muted kind is neither shown nor recorded.</small>
      </div>

      <div className="card">
        <h2>Notifications</h2>
        <div className="column">
          {check("Windows notifications for new alerts", "popups")}
          {check("Hold notifications back during quiet hours", "quietOn")}
        </div>
        {settings.quietOn && (
          <div className="row">
            <label>From
              <select value={settings.quietFrom} onChange={(e) => set({ quietFrom: Number(e.currentTarget.value) })}>
                {hours.map((h) => <option key={h} value={h}>{at(h)}</option>)}
              </select>
            </label>
            <label>Until
              <select value={settings.quietTo} onChange={(e) => set({ quietTo: Number(e.currentTarget.value) })}>
                {hours.map((h) => <option key={h} value={h}>{at(h)}</option>)}
              </select>
            </label>
          </div>
        )}
        <div className="row">
          <button onClick={() => onTest().then(() => setMessage("Sent. If nothing appeared, check Windows notification settings.")).catch((e) => setMessage(String(e)))}>
            Send test notification
          </button>
        </div>
        {message && <small>{message}</small>}
        <small>Alerts held back by quiet hours are still recorded in the alert history.</small>
      </div>

      <div className="card">
        <h2>Monitoring</h2>
        <div className="row">
          <label>Read the drives every
            <select value={settings.pollSeconds} onChange={(e) => set({ pollSeconds: Number(e.currentTarget.value) })}>
              {POLL.map(([s, text]) => <option key={s} value={s}>{text}</option>)}
            </select>
          </label>
          <label>Keep temperature readings for
            <select value={settings.historyDays} onChange={(e) => set({ historyDays: Number(e.currentTarget.value) })}>
              {[1, 3, 7, 14, 30].map((d) => <option key={d} value={d}>{d === 1 ? "1 day" : `${d} days`}</option>)}
            </select>
          </label>
        </div>
        <div className="column">
          {check("Read a USB drive's health when it is plugged in", "usbAuto")}
          {check("If the quick queries get no answer, try the wider search once", "usbWide")}
        </div>
        <small>
          Some USB adapters reset the drive when they are sent a command they do not know. With the first option off,
          a USB drive is read only when you press read on the Overview tab. A new reading interval applies at once.
        </small>
      </div>

      <div className="card">
        <h2>Appearance</h2>
        <div className="row">
          <label>Colours
            <select value={theme} onChange={(e) => onTheme(e.currentTarget.value)}>
              <option value="system">Same as Windows</option>
              <option value="light">Light</option>
              <option value="dark">Dark</option>
            </select>
          </label>
        </div>
        <div className="column">{check("Reduce motion (no pouring, filling or counting effects)", "reduceMotion")}</div>
      </div>

      <div className="card">
        <h2>Safety</h2>
        <div className="column">
          {check("Turn off every change to the disk Windows runs from, in the partition tools", "lockWindowsDisk")}
          {check("Make me type the disk's number before a partition change", "typeToConfirm")}
          {check("Make me tick that the disk is backed up before a partition change", "backupReminder")}
        </div>
        <small>
          These add to the checks the app already makes. Nothing destructive ever starts by itself: every change
          waits for you to press its button. Clone and restore already ask for their own typed confirmation.
        </small>
      </div>

      <div className="card">
        <h2>Backup defaults</h2>
        <div className="row">
          <label>Compression
            <select value={settings.backupCompression} onChange={(e) => set({ backupCompression: e.currentTarget.value as Settings["backupCompression"] })}>
              <option value="none">None</option>
              <option value="lz4">LZ4</option>
              <option value="zstd">Zstandard (recommended)</option>
              <option value="zstd-high">Zstandard high</option>
            </select>
          </label>
          <label>Verify afterwards
            <select value={settings.backupVerify} onChange={(e) => set({ backupVerify: e.currentTarget.value as Settings["backupVerify"] })}>
              <option value="none">None</option>
              <option value="structure">Structure</option>
              <option value="chunks">Every chunk</option>
              <option value="readback">Read-back</option>
            </select>
          </label>
          <label>Split into parts of
            <select value={SPLITS.includes(settings.backupSplitMb) ? settings.backupSplitMb : -1}
              onChange={(e) => set({ backupSplitMb: Number(e.currentTarget.value) < 0 ? settings.backupSplitMb || 2000 : Number(e.currentTarget.value) })}>
              <option value={0}>One file</option>
              <option value={650}>650 MB (CD)</option>
              <option value={4000}>4000 MB (FAT32)</option>
              <option value={25000}>25 000 MB</option>
              {!SPLITS.includes(settings.backupSplitMb) && <option value={-1}>{settings.backupSplitMb} MB</option>}
            </select>
          </label>
        </div>
        <div className="row">
          <label className="grow">Save archives in
            <input type="text" value={settings.backupFolder} placeholder="Ask me each time"
              onChange={(e) => set({ backupFolder: e.currentTarget.value })} />
          </label>
          <button type="button" onClick={async () => {
            const folder = await open({ directory: true, title: "Folder for new backups" }).catch(() => null);
            if (typeof folder === "string") set({ backupFolder: folder });
          }}>Browse…</button>
        </div>
        <div className="column">
          {check("Encrypt new backups", "backupEncrypt")}
          {check("Verify after restoring, ticked at the start", "verifyRestore")}
          {check("Verify after cloning, ticked at the start", "verifyClone")}
        </div>
        <small>These are only where a new backup, restore or clone starts. Each can still be changed on its own screen.</small>
      </div>

      <div className="card">
        <h2>This computer</h2>
        <small>Logs and journals: {dataFolder || "not chosen"}</small>
        <div className="row">
          <button onClick={() => { if (confirm("Put every setting back to its default?")) { onChange({ ...DEFAULT_SETTINGS }); onTheme("system"); } }}>
            Reset all settings
          </button>
        </div>
      </div>
    </>
  );
}
