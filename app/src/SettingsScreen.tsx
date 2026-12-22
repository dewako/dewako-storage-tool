import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import { useIdentity } from "./identity";
import { ALERT_KINDS, DEFAULT_SETTINGS, MAX_LOGO, Settings, TEXT_SIZES } from "./settings";
import { driveKey, DriveOption, DriveOptions } from "./driveOptions";

const POLL: [number, string][] = [[30, "30 seconds"], [60, "1 minute"], [300, "5 minutes"], [900, "15 minutes"], [0, "Only when I press Refresh"]];
const SPLITS = [0, 650, 4000, 25000];
const hours = Array.from({ length: 24 }, (_, h) => h);
const at = (h: number) => `${String(h).padStart(2, "0")}:00`;

/** Settings that apply while the app is open. They are kept on this computer. */
type Listed = { id: number; name: string; serial: string; adapter?: string; bus: string };

export default function SettingsScreen({ settings, onChange, theme, onTheme, onTest, dataFolder, drives, options, onOption, onExport, onImport, tabs }: {
  settings: Settings;
  /** The sidebar tabs that can be left out, by number. */
  tabs: [number, string][];
  drives: Listed[];
  options: DriveOptions;
  onOption: (key: string, patch: Partial<DriveOption>) => void;
  onExport: () => Promise<string>;
  onImport: () => Promise<string>;
  onChange: (s: Settings) => void;
  theme: string;
  onTheme: (t: string) => void;
  onTest: () => Promise<void>;
  dataFolder: string;
}) {
  const [message, setMessage] = useState("");
  const [tools, setTools] = useState<{ installed: boolean; version: string } | null>(null);
  const ident = useIdentity();
  const [startup, setStartup] = useState<boolean | null>(null);
  useEffect(() => { invoke<boolean>("autostart_get").then(setStartup).catch(() => setStartup(null)); }, []);
  useEffect(() => { invoke<{ installed: boolean; version: string }>("tools_status").then(setTools).catch(() => setTools(null)); }, []);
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
  const check = (label: string, key: "trayMode" | "fahrenheit" | "isoDates" | "compact" | "popups" | "quietOn" | "usbAuto" | "usbWide" | "reduceMotion" | "reopenLast" | "confirmQuit" | "keepAwake" | "speedWrites" | "speedAcross" | "backupBackground" | "lockWindowsDisk" | "typeToConfirm" | "backupReminder" | "backupEncrypt" | "verifyRestore" | "verifyClone") => (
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
          <label>Announce a problem again after
            <select value={settings.remindHours} onChange={(e) => set({ remindHours: Number(e.currentTarget.value) })}>
              <option value={0}>Never: once is enough</option>
              {[1, 6, 12, 24, 72].map((h) => <option key={h} value={h}>{h === 1 ? "1 hour" : `${h} hours`}</option>)}
            </select>
          </label>
          <label>Keep the alert history for
            <select value={settings.alertLogDays} onChange={(e) => set({ alertLogDays: Number(e.currentTarget.value) })}>
              <option value={0}>The latest 100 alerts</option>
              {[7, 30, 90, 365].map((d) => <option key={d} value={d}>{d} days</option>)}
            </select>
          </label>
        </div>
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
        <h2>Drives</h2>
        {drives.length ? (
          <table>
            <thead><tr><th>Drive</th><th>Your name for it</th><th>Hide it</th><th>No alerts</th></tr></thead>
            <tbody>
              {drives.map((d) => {
                const key = driveKey(d);
                const o = options[key] ?? {};
                return (
                  <tr key={d.id}>
                    <td>{d.adapter ? `${d.name} (${d.bus})` : `${d.name}${d.bus ? ` (${d.bus})` : ""}`}</td>
                    <td><input type="text" maxLength={80} value={o.nickname ?? ""} placeholder="Its own name"
                      aria-label={`Name for ${d.name}`} onChange={(e) => onOption(key, { nickname: e.currentTarget.value })} /></td>
                    <td><input type="checkbox" checked={!!o.hidden} aria-label={`Hide ${d.name}`} onChange={(e) => onOption(key, { hidden: e.currentTarget.checked })} /></td>
                    <td><input type="checkbox" checked={!!o.mute} aria-label={`Mute alerts for ${d.name}`} onChange={(e) => onOption(key, { mute: e.currentTarget.checked })} /></td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        ) : <small>No drives are connected.</small>}
        <small>
          Choices are kept by serial number, so they follow the drive. A name chosen here is shown on every screen.
          A hidden drive is left out of the drive strip, not from the lists of disks on Partitions, Backup, Clone and Restore.
        </small>
      </div>

      <div className="card">
        <h2>Starting and closing</h2>
        <div className="column">
          {check("Keep running in the notification area when the window is closed", "trayMode")}
          <label className="check">
            <input type="checkbox" checked={!!startup} disabled={startup === null}
              onChange={(e) => {
                const on = e.currentTarget.checked;
                invoke("autostart_set", { on }).then(() => setStartup(on)).catch((err) => setMessage(String(err)));
              }} />
            Start with Windows (hidden in the notification area when that is on)
          </label>
          {check("Open on the tab and drive I used last", "reopenLast")}
          {check("Ask before closing the app while a backup, restore or clone is running", "confirmQuit")}
          {check("Keep Windows awake while one of them is running", "keepAwake")}
        </div>
      </div>

      <div className="card">
        <h2>Scheduled health checks</h2>
        <div className="row">
          <label>Run a short self-test of every drive
            <select value={settings.scheduleChecks} onChange={(e) => set({ scheduleChecks: e.currentTarget.value as Settings["scheduleChecks"] })}>
              <option value="off">Never</option>
              <option value="daily">Every day</option>
              <option value="weekly">Every Sunday</option>
            </select>
          </label>
          {settings.scheduleChecks !== "off" && (
            <label>At
              <select value={settings.scheduleHour} onChange={(e) => set({ scheduleHour: Number(e.currentTarget.value) })}>
                {hours.map((h) => <option key={h} value={h}>{at(h)}</option>)}
              </select>
            </label>
          )}
        </div>
        <small>
          A short test does not erase or change files. It runs only while this app is running (with the notification-area
          option on, that is whenever you are signed in), and a missed time runs when the app next starts. A failed test raises an
          alert. Drives that do not offer self-tests are skipped. Scheduled backups are not offered: an encrypted backup would need
          its password stored, which this app never does.
        </small>
      </div>

      <div className="card">
        <h2>Speed test defaults</h2>
        <div className="row">
          <label>Each test lasts
            <select value={settings.speedSeconds} onChange={(e) => set({ speedSeconds: Number(e.currentTarget.value) })}>
              {[2, 5, 10, 20, 30].map((s) => <option key={s} value={s}>{s} seconds</option>)}
            </select>
          </label>
        </div>
        <div className="column">
          {check("Include write tests (they use a temporary hidden file)", "speedWrites")}
          {check("Read across the whole drive", "speedAcross")}
        </div>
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
        <div className="row">
          <label>Text size
            <select value={settings.textSize} onChange={(e) => set({ textSize: Number(e.currentTarget.value) })}>
              {TEXT_SIZES.map((p) => <option key={p} value={p}>{p}%</option>)}
            </select>
          </label>
          <label>Sizes are counted
            <select value={settings.sizeUnits} onChange={(e) => set({ sizeUnits: e.currentTarget.value as Settings["sizeUnits"] })}>
              <option value="mixed">As each screen does now</option>
              <option value="decimal">GB, 1000-based (as drive makers count)</option>
              <option value="binary">GiB, 1024-based (as Windows counts)</option>
            </select>
          </label>
        </div>
        <div className="column">
          {check("Show temperatures in Fahrenheit", "fahrenheit")}
          {check("Write dates as 2026-12-31 23:59", "isoDates")}
          {check("Tighter spacing", "compact")}
          {check("Reduce motion (no pouring, filling or counting effects)", "reduceMotion")}
        </div>
        <h3>Sidebar tabs to show</h3>
        <div className="row">
          {tabs.map(([n, text]) => (
            <label className="check" key={n}>
              <input type="checkbox" checked={!settings.hiddenTabs.includes(n)}
                onChange={(e) => set({ hiddenTabs: e.currentTarget.checked ? settings.hiddenTabs.filter((t) => t !== n) : [...settings.hiddenTabs, n] })} />
              {text}
            </label>
          ))}
        </div>
        <small>Settings is always shown. Alert limits are always in °C; alerts keep working for a hidden Alerts tab. Sizes and units change at once.</small>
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
        <div className="row">
          <label>Worker threads
            <select value={settings.backupWorkers} onChange={(e) => set({ backupWorkers: Number(e.currentTarget.value) })}>
              <option value={0}>Let the app choose</option>
              {[1, 2, 4, 8, 16].map((n) => <option key={n} value={n}>{n}</option>)}
            </select>
          </label>
        </div>
        <div className="column">
          {check("Run backups at low priority, so the PC stays usable", "backupBackground")}
          {check("Encrypt new backups", "backupEncrypt")}
          {check("Verify after restoring, ticked at the start", "verifyRestore")}
          {check("Verify after cloning, ticked at the start", "verifyClone")}
        </div>
        <small>These are only where a new backup, restore or clone starts. Each can still be changed on its own screen.</small>
      </div>

      <div className="card">
        <h2>Drive reports</h2>
        <div className="row">
          <label className="grow">Company name
            <input type="text" maxLength={80} value={settings.reportCompany} placeholder="Not printed"
              onChange={(e) => set({ reportCompany: e.currentTarget.value })} />
          </label>
        </div>
        <div className="row">
          <label className="grow">Line at the foot of the page
            <input type="text" maxLength={200} value={settings.reportFooter} placeholder="Not printed"
              onChange={(e) => set({ reportFooter: e.currentTarget.value })} />
          </label>
        </div>
        <div className="row">
          {settings.reportLogo && <img src={settings.reportLogo} alt="Logo" style={{ maxHeight: 40, maxWidth: 140 }} />}
          <button type="button" onClick={async () => {
            const path = await open({ title: "Logo for reports", filters: [{ name: "Picture", extensions: ["png", "jpg", "jpeg", "gif", "webp", "svg"] }] }).catch(() => null);
            if (typeof path !== "string") return;
            invoke<string>("read_logo", { path }).then((logo) => set({ reportLogo: logo })).catch((e) => setMessage(String(e)));
          }}>{settings.reportLogo ? "Change logo…" : "Choose a logo…"}</button>
          {settings.reportLogo && <button type="button" onClick={() => set({ reportLogo: "" })}>Remove logo</button>}
        </div>
        <small>Printed at the top and foot of each saved drive report. A logo can be up to {Math.round(MAX_LOGO / 1000)} KB.</small>
      </div>

      <div className="card">
        <h2>Tools</h2>
        <small>
          S.M.A.R.T. health comes from smartmontools: {tools === null ? "checking…" : tools.installed ? tools.version : "not found. Drives cannot report their health until it is installed in its standard folder."}
        </small>
        <div className="row">
          <button type="button" onClick={async () => {
            const lines = [
              `${ident?.product ?? "Dewako Storage Suite"} ${ident?.version ?? ""} · ${ident?.winpe ? "WinPE recovery environment" : "Windows"}`,
              `smartmontools: ${tools?.installed ? tools.version : "not found"}`,
              `Logs and journals: ${dataFolder || "not chosen"}`,
              "", "Drives (serial numbers left out):",
              ...drives.map((d) => `  disk ${d.id}: ${d.name}${d.adapter ? ` (adapter ${d.adapter})` : ""} · ${d.bus}`),
              "", "Settings:", JSON.stringify({ ...settings, reportLogo: settings.reportLogo ? "(picture)" : "", backupFolder: settings.backupFolder ? "(set)" : "" }),
            ];
            try {
              await navigator.clipboard.writeText(lines.join("\n"));
              setMessage("Copied. Paste it where you ask for help.");
            } catch (e) {
              setMessage(String(e));
            }
          }}>Copy diagnostics</button>
        </div>
        <small>The copy holds versions, drive names and settings, no serial numbers, and is not sent anywhere.</small>
      </div>

      <div className="card">
        <h2>This computer</h2>
        <small>Logs and journals: {dataFolder || "not chosen"}</small>
        <div className="row">
          <button type="button" onClick={() => onExport().then((m) => setMessage(m)).catch((e) => setMessage(String(e?.message ?? e)))}>Export settings…</button>
          <button type="button" onClick={() => onImport().then((m) => m && setMessage(m)).catch((e) => setMessage(String(e?.message ?? e)))}>Import settings…</button>
        </div>
        <div className="row">
          <button onClick={() => { if (confirm("Put every setting back to its default?")) { onChange({ ...DEFAULT_SETTINGS }); onTheme("system"); } }}>
            Reset all settings
          </button>
        </div>
      </div>
    </>
  );
}
