import { useId } from "react";
import { ringColors } from "./cloneFlowColors";

const DIGITS = 18;

function Drive({ label, detail, percent, fill, running }: {
  label: string; detail: string; percent: number; fill: number; running: boolean;
}) {
  const id = useId().replace(/:/g, "");
  const [a, b] = ringColors(percent);
  const r = 52, length = 2 * Math.PI * r;
  const level = 106 - fill * 0.96; // inner circle spans y 16..104; the wave reaches 6 above its level
  return (
    <figure className={`flow-drive${running ? " live" : ""}`}>
      <svg viewBox="0 0 120 120" role="img" aria-label={`${label}: ${percent.toFixed(1)}%`}>
        <defs>
          <linearGradient id={`g${id}`} x1="0" y1="0" x2="1" y2="1">
            <stop offset="0" stopColor={a} />
            <stop offset="1" stopColor={b} />
            {running && (
              <animateTransform attributeName="gradientTransform" type="rotate"
                from="0 .5 .5" to="360 .5 .5" dur="4s" repeatCount="indefinite" />
            )}
          </linearGradient>
          <clipPath id={`c${id}`}><circle cx="60" cy="60" r="44" /></clipPath>
        </defs>
        <circle className="flow-track" cx="60" cy="60" r={r} />
        <circle cx="60" cy="60" r="44" className="flow-disc" />
        <g clipPath={`url(#c${id})`}>
          <g className="flow-liquid" style={{ transform: `translateY(${level}px)` }}>
            <path className="flow-wave" fill={`url(#g${id})`}
              d="M-120 0 q15 -6 30 0 t30 0 t30 0 t30 0 t30 0 t30 0 t30 0 t30 0 t30 0 t30 0 t30 0 t30 0 V140 H-120 Z" />
          </g>
        </g>
        <circle className="flow-ring" cx="60" cy="60" r={r} stroke={`url(#g${id})`}
          strokeDasharray={`${(percent / 100) * length} ${length}`} transform="rotate(-90 60 60)" />
        <text x="60" y="66" textAnchor="middle">{Math.floor(percent)}%</text>
      </svg>
      <figcaption><b>{label}</b><small>{detail}</small></figcaption>
    </figure>
  );
}

/**
 * Source and target as rings that fill with the copy, with zeros and ones streaming between them.
 * The source ring shows how much has been read; the target ring and its contents show how much is written.
 */
export function CloneFlow({ source, target, percent, running, phase }: {
  source: { label: string; detail: string };
  target: { label: string; detail: string };
  percent: number; running: boolean; phase: string;
}) {
  const verifying = phase === "Verifying";
  return (
    <div className={`flow${verifying ? " verify" : ""}`}>
      <Drive {...source} percent={percent} fill={100} running={running} />
      <div className="flow-lane" aria-hidden="true">
        {running && Array.from({ length: DIGITS }, (_, i) => (
          <span key={i} style={{
            top: `${6 + ((i * 37) % 62)}%`,
            animationDelay: `${-(i * 0.23) % 2.4}s`,
            animationDuration: `${1.8 + ((i * 7) % 9) / 10}s`,
            color: ringColors((percent + i * 6) % 100)[i % 2],
          }}>{((i * 13) >> 2) % 2}</span>
        ))}
        <i className="flow-arrow">{running ? (verifying ? "comparing" : "copying") : percent >= 100 ? "done" : "stopped"}</i>
      </div>
      <Drive {...target} percent={percent} fill={verifying ? 100 : percent} running={running} />
    </div>
  );
}
