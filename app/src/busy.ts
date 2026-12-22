/** Which long jobs are running now, so the app can warn before it is closed and keep Windows awake. */
const running = new Set<string>();
const listeners = new Set<(n: number) => void>();

export function setBusy(id: string, on: boolean) {
  if (on === running.has(id)) return;
  if (on) running.add(id);
  else running.delete(id);
  listeners.forEach((f) => f(running.size));
}

export const busyCount = () => running.size;

export function onBusy(f: (n: number) => void) {
  listeners.add(f);
  return () => { listeners.delete(f); };
}
