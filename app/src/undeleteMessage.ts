export type Recovered = { folder: string; saved: number; overwritten: string[]; unchecked: number; corrupt: string[] };

/** What the desktop screen says after a recovery: a saved file is not by itself a recovered one. */
export function restoredMessage(done: Recovered, asked: number): string {
  let text = `Saved ${done.saved} of ${asked} files to ${done.folder}.`;
  const overwritten = done.overwritten.length;
  if (overwritten && overwritten >= done.saved) text += " None of them was recovered intact: their space had been reused.";
  else if (overwritten) text += ` ${overwritten} of them came from reused space and probably do not hold the original content: ${done.overwritten.slice(0, 5).join(", ")}${overwritten > 5 ? "…" : ""}.`;
  if (done.unchecked) text += ` ${done.unchecked} could not be checked against the drive's records.`;
  if (done.corrupt.length) text += ` Removed because they did not read back as written: ${done.corrupt.slice(0, 5).join(", ")}.`;
  return text;
}

/** What the desktop screen says when a search for deleted files finishes. */
export function undeleteMessage(found: number, where: string, incomplete: boolean): string {
  if (found === 1) return "1 deleted file is recorded with its name.";
  if (found) return `${found.toLocaleString()} deleted files are recorded with their names.`;
  // A search that left something out cannot say that nothing is recorded.
  return incomplete
    ? `No deleted files were found in the parts of ${where} that could be searched.`
    : `No deleted files are still recorded in ${where}.`;
}
