import PixelBar from "./PixelBar";

type Side = { label: string; detail: string };

/** What a clone or an image is copying from and to, with its progress bar. */
export function CloneFlow({ source, target, percent, running, phase }: {
  source: Side; target: Side; percent: number; running: boolean; phase: string;
}) {
  const side = ({ label, detail }: Side) => <div><b>{label}</b><small>{detail}</small></div>;
  return (
    <>
      <div className="flow">
        {side(source)}
        <span>{running ? (phase === "Verifying" ? "comparing" : "copying") : percent >= 100 ? "done" : "stopped"}</span>
        {side(target)}
      </div>
      <PixelBar task live={running} value={percent} label={`${source.label} to ${target.label}`} />
    </>
  );
}
