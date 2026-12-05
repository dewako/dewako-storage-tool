import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";

// Hide the web view's own right-click menu. Text boxes keep it for copy and paste,
// and the Partitions screen shows its own menu.
window.addEventListener("contextmenu", (e) => {
  if (!(e.target as HTMLElement).closest("input[type=text], input[type=number], textarea")) e.preventDefault();
});

// Pointing at or right-clicking a tile refills its bars and health ring from zero,
// except on the Partitions tab.
const METERS = ".card, aside button, .parts button";

function replay(box: Element) {
  if (matchMedia("(prefers-reduced-motion: reduce)").matches) return;
  // The Partitions tab stays still: no refilling bars or counting numbers there.
  if (box.closest(".shell.still")) return;
  const timing = { duration: 900, easing: "ease-out" };
  // Only the starting point is given, so each one ends at its real level.
  box.querySelectorAll(".bar i").forEach((bar) => bar.animate([{ width: "0%", offset: 0 }], timing));
  box.querySelectorAll(".gauge circle.value").forEach((ring) =>
    ring.animate([{ strokeDasharray: "0 100", offset: 0 }], timing));
  if (box.querySelector(".bar i, .gauge circle.value")) countUp(box, timing.duration);
}

// The real text of each number being counted, and the last frame written over it.
const counting = new Map<Node, { real: string; shown: string }>();

/** Counts the percentages and temperatures in a tile up from zero, in step with its bars. */
function countUp(box: Element, duration: number) {
  const walker = document.createTreeWalker(box, NodeFilter.SHOW_TEXT);
  for (let node = walker.nextNode(); node; node = walker.nextNode()) {
    const text = node as Text;
    const real = text.data;
    if (counting.has(text) || !/\d(%| °C)/.test(real)) continue;
    const state = { real, shown: real };
    counting.set(text, state);
    const start = performance.now();
    const frame = (now: number) => {
      // The app wrote a newer reading while we were counting, so leave it alone.
      if (text.data !== state.shown) return void counting.delete(text);
      const done = Math.min(1, Math.max(0, (now - start) / duration));
      const eased = 1 - (1 - done) ** 3;
      state.shown = done === 1 ? state.real : state.real.replace(/\d+(\.\d+)?(?=%| °C)/g,
        (n) => (Number(n) * eased).toFixed(n.split(".")[1]?.length ?? 0));
      text.data = state.shown;
      if (done < 1) requestAnimationFrame(frame);
      else counting.delete(text);
    };
    frame(start);
  }
}

window.addEventListener("pointerover", (e) => {
  const box = (e.target as Element).closest(METERS);
  // Only on arrival, not when moving between things inside the same tile.
  if (box && !box.contains(e.relatedTarget as Node | null)) replay(box);
});
window.addEventListener("contextmenu", (e) => {
  const box = (e.target as Element).closest(METERS);
  if (box) replay(box);
});

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>,
);
