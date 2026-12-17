import { ReactNode, useEffect, useRef, useState } from "react";
import Icon from "./icons";

/** The row of drives. Instead of a scrollbar, an arrow appears on each side that has more. */
export default function DriveStrip({ children }: { children: ReactNode }) {
  const row = useRef<HTMLDivElement>(null);
  const [more, setMore] = useState({ left: false, right: false });

  function measure() {
    const el = row.current;
    if (!el) return;
    const left = el.scrollLeft > 1, right = el.scrollLeft + el.clientWidth < el.scrollWidth - 1;
    setMore((was) => (was.left === left && was.right === right ? was : { left, right }));
  }

  // Drives come and go and the window is resized, so look again after every change.
  useEffect(measure);
  useEffect(() => {
    const sizes = new ResizeObserver(measure);
    sizes.observe(row.current!);
    return () => sizes.disconnect();
  }, []);

  const move = (way: number) => row.current?.scrollBy({ left: way * row.current.clientWidth * 0.7, behavior: "smooth" });
  return (
    <div className="strip">
      {more.left && (
        <button type="button" className="arrow left" aria-label="Show drives to the left" onClick={() => move(-1)}>
          <Icon name="left" />
        </button>
      )}
      <div className="drives" ref={row} onScroll={measure}
        onWheel={(e) => { row.current!.scrollLeft += e.deltaY; }}>
        {children}
      </div>
      {more.right && (
        <button type="button" className="arrow right" aria-label="Show drives to the right" onClick={() => move(1)}>
          <Icon name="right" />
        </button>
      )}
    </div>
  );
}
