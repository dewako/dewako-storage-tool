import { useEffect, useRef } from "react";

// The weld progress bar: square cells in a slot, with a welding arc and sparks at the leading
// edge of a running task, and a flash when it finishes. A task's bar has two rows, a meter one.
// Acid green on a dark slot in the dark theme, the logo's violet on a pale one in the light theme;
// the style sheet holds the colours.
/** Room around the slot for sparks to fly into. It stays inside a card's padding, so nothing scrolls. */
const ROOMX = 12, ROOMY = 14;

const rand = (i: number, j = 0) => {
  const s = Math.sin(i * 127.1 + j * 311.7) * 43758.5453;
  return s - Math.floor(s);
};

type Props = {
  /** 0 to 100, or null while the size of the task is not known yet. */
  value: number | null;
  /** A task is running: the arc burns. Meters that only show an amount leave this off. */
  live?: boolean;
  /** A task's bar, not a meter: three rows of cells, and a flash when it reaches 100. */
  task?: boolean;
  /** A meter's own colour, as a CSS variable name, for bars whose colour means something. */
  color?: string;
  label?: string;
};

export default function PixelBar({ value, live = false, task = false, color, label }: Props) {
  const box = useRef<HTMLSpanElement>(null);
  const canvas = useRef<HTMLCanvasElement>(null);
  const props = useRef({ value, live, task, color });
  const wake = useRef(() => {});
  props.current = { value, live, task, color };

  useEffect(() => {
    const el = box.current!, cv = canvas.current!, g = cv.getContext("2d");
    if (!g) return;
    const still = matchMedia("(prefers-reduced-motion: reduce)");
    const dark = matchMedia("(prefers-color-scheme: dark)");
    let shown = 0, frameId = 0, finishedAt: number | null = null, last = 0, W = 0, H = 0;

    function draw(now: number) {
      frameId = 0;
      const { value, live, task, color } = props.current;
      const target = Math.min(100, Math.max(0, value ?? 0));
      const dt = last ? Math.min(0.1, (now - last) / 1000) : 0.016;
      last = now;
      shown = still.matches || document.documentElement.dataset.motion === "reduced" ? target : shown + (target - shown) * (1 - Math.exp(-dt * 5));
      if (Math.abs(target - shown) < 0.15) shown = target;
      const complete = task && target >= 100;
      if (!complete) finishedAt = null;
      else if (finishedAt === null && shown >= 99) finishedAt = now;
      const age = finishedAt === null ? Infinity : (now - finishedAt) / 1000;
      const welding = live && !still.matches && finishedAt === null;

      // A named colour is a token; let the browser turn it into one the canvas understands.
      cv.style.color = color ? `var(${color})` : "";
      const style = getComputedStyle(el);
      const token = (name: string) => style.getPropertyValue(name).trim();
      const lit = color ? getComputedStyle(cv).color : token("--bar-lit");
      const unlit = token("--bar-off"), hot = token("--bar-hot"), sparks = token("--bar-sparks").split(" ");

      const rows = task ? 2 : 1, gap = task ? 2 : 1, pad = task ? 7 : 2;
      const cell = (H - pad * 2 - gap * (rows - 1)) / rows;
      const cols = Math.max(1, Math.floor((W - pad * 2 + gap) / (cell + gap)));
      const step = (W - pad * 2 + gap) / cols;
      const filled = Math.round((shown / 100) * cols);
      const edge = pad + filled * step;

      g!.clearRect(-ROOMX, -ROOMY, W + ROOMX * 2, H + ROOMY * 2);
      g!.beginPath();
      g!.roundRect(0.5, 0.5, W - 1, H - 1, task ? 6 : 4);
      g!.fillStyle = token("--bar-slot");
      g!.fill();
      g!.strokeStyle = token("--bar-edge");
      g!.stroke();

      // One soft glow under the lit run, brighter while a finished task settles.
      if (filled > 0) {
        g!.save();
        g!.shadowColor = lit;
        g!.shadowBlur = age < 1 ? 24 - age * 14 : task ? 10 : 5;
        g!.globalAlpha = 0.3;
        g!.fillStyle = lit;
        g!.fillRect(pad, pad, edge - pad - gap, H - pad * 2);
        g!.restore();
      }
      // With the size unknown, a short run of cells travels along the slot.
      const reading = welding && value === null ? Math.floor((now / 25) % (cols + 8)) : -1;
      for (let x = 0; x < cols; x++) {
        for (let y = 0; y < rows; y++) {
          const on = x < filled || (x <= reading && x > reading - 8);
          g!.globalAlpha = on ? 0.78 + 0.22 * (welding ? Math.abs(Math.sin(now / 450 + rand(x, y) * 6)) : rand(x, y)) : 1;
          g!.fillStyle = !on ? unlit : welding && x === filled - 1 ? hot : lit;
          g!.fillRect(pad + x * step, pad + y * (cell + gap), step - gap, cell);
        }
      }
      g!.globalAlpha = 1;

      if (welding && value !== null && shown < 100) {
        const cy = H / 2, size = task ? 1 : 0.6;
        const flicker = 0.6 + 0.4 * rand(Math.floor(now / 55));
        const arc = g!.createRadialGradient(edge, cy, 0, edge, cy, 24 * size);
        arc.addColorStop(0, `rgba(255,255,255,${flicker})`);
        arc.addColorStop(0.2, `rgba(255,246,192,${0.85 * flicker})`);
        arc.addColorStop(0.5, `rgba(255,176,46,${0.35 * flicker})`);
        arc.addColorStop(1, "rgba(255,138,0,0)");
        g!.fillStyle = arc;
        g!.fillRect(edge - 24, cy - 24, 48, 48);
        g!.lineCap = "round";
        for (let i = 0; i < 26; i++) {
          const life = 0.3 + rand(i, 1) * 0.4;
          const t = (now / 1000 + rand(i, 2) * life) % life;
          const born = Math.floor((now / 1000 + rand(i, 2) * life) / life);
          const angle = rand(i, born) * Math.PI * 2, speed = (40 + rand(born, i) * 90) * size;
          const vx = Math.cos(angle) * speed, vy = Math.sin(angle) * speed - 20 * size;
          const px = edge + vx * t, py = cy + vy * t + 110 * size * t * t;
          g!.globalAlpha = 1 - t / life;
          g!.strokeStyle = sparks[i % sparks.length];
          g!.lineWidth = 0.8 + rand(i, 3) * 0.8;
          g!.beginPath();
          g!.moveTo(px, py);
          g!.lineTo(px - vx * 0.05, py - (vy + 220 * size * t) * 0.05);
          g!.stroke();
        }
        g!.globalAlpha = 1;
      }

      if (age < 0.5 && !still.matches) {
        g!.globalAlpha = 0.85 * (1 - age / 0.5);
        g!.fillStyle = "#fff";
        g!.fillRect(pad, pad, W - pad * 2, H - pad * 2);
        g!.globalAlpha = 1;
      }

      const moving = welding || shown !== target || (complete && age < 1);
      if (moving && !still.matches) frameId = requestAnimationFrame(draw);
      else last = 0;
    }

    const redraw = () => {
      if (!frameId) frameId = requestAnimationFrame(draw);
    };
    const resize = () => {
      const dpr = devicePixelRatio || 1;
      W = el.clientWidth;
      H = el.clientHeight;
      cv.width = (W + ROOMX * 2) * dpr;
      cv.height = (H + ROOMY * 2) * dpr;
      cv.style.width = `${W + ROOMX * 2}px`;
      cv.style.height = `${H + ROOMY * 2}px`;
      g.setTransform(dpr, 0, 0, dpr, ROOMX * dpr, ROOMY * dpr);
      redraw();
    };
    // Pointing at a tile refills its bars from zero.
    const replay = () => {
      shown = 0;
      redraw();
    };
    wake.current = redraw;
    const sizes = new ResizeObserver(resize);
    sizes.observe(el);
    const themes = new MutationObserver(redraw);
    themes.observe(document.documentElement, { attributeFilter: ["data-theme"] });
    dark.addEventListener("change", redraw);
    el.addEventListener("replay", replay);
    resize();
    return () => {
      cancelAnimationFrame(frameId);
      sizes.disconnect();
      themes.disconnect();
      dark.removeEventListener("change", redraw);
      el.removeEventListener("replay", replay);
    };
  }, []);

  useEffect(() => wake.current(), [value, live, task, color]);

  return (
    <span ref={box} className={task ? "pixbar task" : "pixbar"} role={task ? "progressbar" : "img"}
      aria-label={label ?? (value === null ? "Working" : `${Math.round(value)}%`)}
      aria-valuemin={task ? 0 : undefined} aria-valuemax={task ? 100 : undefined}
      aria-valuenow={task && value !== null ? Math.round(value) : undefined}>
      <canvas ref={canvas} />
    </span>
  );
}
