import { useEffect, useRef } from "react";

// The pixel progress bar: a pill of small square cells, sparks breaking at the leading edge,
// and a green wave with a burst of particles when a task finishes.

type Rgb = [number, number, number];
const BLUE: Rgb = [66, 82, 190], BLUE2: Rgb = [88, 112, 224], CYAN: Rgb = [198, 244, 255];
const GREEN: Rgb = [52, 128, 90], GREEN2: Rgb = [96, 196, 138];
const CELL = 2.5, HEADROOM = 24, SWEEP = 1.2, BURST = 1.9;

const clamp = (x: number) => Math.min(1, Math.max(0, x));
const mix = (a: Rgb, b: Rgb, k: number): Rgb => [a[0] + (b[0] - a[0]) * k, a[1] + (b[1] - a[1]) * k, a[2] + (b[2] - a[2]) * k];
const rgb = (c: Rgb, a = 1) => `rgba(${c[0] | 0},${c[1] | 0},${c[2] | 0},${a})`;
const rand = (i: number, j = 0) => {
  const s = Math.sin(i * 127.1 + j * 311.7) * 43758.5453;
  return s - Math.floor(s);
};

type Props = {
  /** 0 to 100, or null while the size of the task is not known yet. */
  value: number | null;
  /** A task is running: the edge sparks. Meters that only show an amount leave this off. */
  live?: boolean;
  /** A task's bar, not a meter: taller, and it turns green when it reaches 100. */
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
      shown = still.matches ? target : shown + (target - shown) * (1 - Math.exp(-dt * 5));
      if (Math.abs(target - shown) < 0.15) shown = target;
      const complete = task && target >= 100;
      if (!complete) finishedAt = null;
      else if (finishedAt === null && shown >= 99) finishedAt = now;
      const age = finishedAt === null ? 0 : still.matches ? BURST : (now - finishedAt) / 1000;
      const sweep = finishedAt === null ? -1 : clamp(age / SWEEP) * (W + 120) - 60;

      const style = getComputedStyle(el);
      const read = (name: string) => style.getPropertyValue(name).split(",").map(Number) as Rgb;
      const track = read("--bar-track"), ahead = read("--bar-glow");
      // A named colour is a token; let the browser turn it into one the canvas understands.
      cv.style.color = color ? `var(${color})` : "";
      const own = color ? getComputedStyle(cv).color : "";
      const edge = (shown / 100) * W;
      const frame = Math.floor((now / 1000) * 14);
      const sparking = live && !still.matches && finishedAt === null;

      g!.clearRect(0, 0, W, HEADROOM + H);
      g!.save();
      g!.beginPath();
      g!.roundRect(0, HEADROOM, W, H, H / 2);
      g!.clip();
      g!.fillStyle = rgb(track, 0.55);
      g!.fillRect(0, HEADROOM, W, H);
      for (let cx = 0; cx * CELL < W; cx++) {
        const x = cx * CELL, d = x - edge;
        for (let cy = 0; cy * CELL < H; cy++) {
          const r = rand(cx, cy), f = rand(cx + frame * 7, cy);
          let c = track, filled = false;
          if (d >= 0) {
            // A soft glow ahead of the edge; with nothing done yet it drifts, as if reading.
            if (sparking) {
              const reading = shown === 0 ? 0.6 + 0.4 * Math.sin(now / 250 - cx / 6) : 1;
              c = mix(track, ahead, clamp(1 - d / (W * 0.17)) ** 1.5 * 0.9 * reading);
            }
          } else if (shown > 0) {
            filled = true;
            c = mix(BLUE, BLUE2, r);
            const near = clamp(1 + d / 55);
            if (sparking && shown < 100 && f < near * 0.65) c = mix(c, CYAN, near);
            else if (d > -100 && f > 0.985 && sparking) c = track;
          }
          let paint = filled && own ? own : "";
          if (x < sweep) {
            c = mix(mix(GREEN, GREEN2, r * 0.5), CYAN, clamp(1 - (sweep - x) / 70));
            paint = "";
          }
          g!.fillStyle = paint || rgb(c);
          g!.fillRect(x, HEADROOM + cy * CELL, CELL - 0.7, CELL - 0.7);
        }
      }
      if (sparking && shown > 0 && shown < 100) {
        for (let i = 0; i < 45; i++) {
          const a = rand(i, frame), b = rand(frame, i);
          g!.fillStyle = rgb(CYAN, 0.35 + 0.65 * b);
          g!.fillRect(edge + a * a * 34 - 18, HEADROOM + b * (H - 2), 2, 2);
        }
      }
      g!.restore();

      if (finishedAt !== null && age < BURST) {
        for (let i = 0; i < 90; i++) {
          const x = rand(i, 1) * W, born = ((x + 60) / (W + 120)) * SWEEP, old = age - born;
          const life = 0.4 + rand(i, 2) * 0.5;
          if (old < 0 || old > life) continue;
          const px = x + (rand(i, 3) - 0.5) * 50 * old;
          const py = HEADROOM + 2 - (30 + rand(i, 4) * 40) * old + 70 * old * old;
          g!.fillStyle = rgb(CYAN, 1 - old / life);
          g!.beginPath();
          g!.arc(px, py, 0.8 + rand(i, 5) * 1.6, 0, 7);
          g!.fill();
        }
      }

      const moving = sparking || shown !== target || (complete && age < BURST);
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
      cv.width = W * dpr;
      cv.height = (HEADROOM + H) * dpr;
      cv.style.height = `${HEADROOM + H}px`;
      g.setTransform(dpr, 0, 0, dpr, 0, 0);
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
