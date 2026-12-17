/** What the desktop screen says when a search for deleted files finishes. */
export function undeleteMessage(found: number, where: string, incomplete: boolean): string {
  if (found === 1) return "1 deleted file is recorded with its name.";
  if (found) return `${found.toLocaleString()} deleted files are recorded with their names.`;
  // A search that left something out cannot say that nothing is recorded.
  return incomplete
    ? `No deleted files were found in the parts of ${where} that could be searched.`
    : `No deleted files are still recorded in ${where}.`;
}
