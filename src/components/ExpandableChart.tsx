import {
  useEffect,
  useMemo,
  useRef,
  useState,
  type PointerEvent as ReactPointerEvent,
  type ReactNode,
  type TouchEvent as ReactTouchEvent,
  type WheelEvent as ReactWheelEvent,
} from "react";
import { createPortal } from "react-dom";
import { Maximize2, RotateCcw, X } from "lucide-react";

export interface ChartAxisTick {
  label: string;
  /** Normalized vertical position within the SVG viewBox (0 = top, 1 = bottom). */
  yFrac: number;
  color?: string;
}

export interface ChartScrubReadout {
  /** Normalized X position (0..1) inside the SVG viewBox where the crosshair line sits. */
  xFrac: number;
  primary: string;
  secondary?: string;
}

export interface ExpandableChartProps {
  title: string;
  subtitle?: string;
  /** Optional legend or footer rendered inside the modal below the chart. */
  legend?: ReactNode;
  /** Left margin fraction of the plot inside the SVG viewBox (0..1). Defaults to 0. */
  plotLeftFrac?: number;
  /** Right margin fraction of the plot inside the SVG viewBox (0..1). Defaults to 1. */
  plotRightFrac?: number;
  /** Sticky left Y-axis ticks shown when zoomed in (> 1x). */
  leftAxis?: ChartAxisTick[];
  /** Sticky right Y-axis ticks shown when zoomed in (> 1x). */
  rightAxis?: ChartAxisTick[];
  /** Resolves a normalized plot-area X fraction (0..1) into a crosshair + readout. */
  resolveScrub?: (plotXNorm: number, zoom: number) => ChartScrubReadout | null;
  /** Render the chart SVG. Receives `{ expanded, zoom, compact }`. */
  children: (ctx: { expanded: boolean; zoom: number; compact: boolean }) => ReactNode;
}

let activeModalCloseFn: (() => void) | null = null;

/**
 * Closes any currently open ExpandableChart fullscreen modal.
 * Returns true if a modal was open and closed, false otherwise.
 */
export function closeActiveExpandedChart(): boolean {
  if (activeModalCloseFn) {
    activeModalCloseFn();
    return true;
  }
  return false;
}

const ZOOM_PRESETS = [1, 2, 4, 8] as const;

function clampZoom(z: number): number {
  return Math.max(1, Math.min(8, Math.round(z * 100) / 100));
}

export function ExpandableChart({
  title,
  subtitle,
  legend,
  plotLeftFrac = 0,
  plotRightFrac = 1,
  leftAxis,
  rightAxis,
  resolveScrub,
  children,
}: ExpandableChartProps) {
  const [expanded, setExpanded] = useState(false);
  const [zoom, setZoom] = useState(1);
  const [compact, setCompact] = useState<boolean>(() =>
    typeof window !== "undefined" ? window.innerWidth < 600 : false
  );
  const [scrubXNorm, setScrubXNorm] = useState<number | null>(null);
  const scrollRef = useRef<HTMLDivElement | null>(null);
  const canvasRef = useRef<HTMLDivElement | null>(null);
  const pinchStartRef = useRef<{ dist: number; zoom: number } | null>(null);
  const pointerDownRef = useRef<{ id: number; startX: number; moved: boolean } | null>(null);

  useEffect(() => {
    if (typeof window === "undefined") return;
    const mq = window.matchMedia("(max-width: 599px)");
    const sync = () => setCompact(mq.matches);
    sync();
    mq.addEventListener("change", sync);
    return () => mq.removeEventListener("change", sync);
  }, []);

  const closeModal = () => {
    setExpanded(false);
    setZoom(1);
    setScrubXNorm(null);
    pinchStartRef.current = null;
  };

  useEffect(() => {
    if (!expanded) return;
    const handler = () => closeModal();
    activeModalCloseFn = handler;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        closeModal();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => {
      window.removeEventListener("keydown", onKey);
      if (activeModalCloseFn === handler) {
        activeModalCloseFn = null;
      }
    };
  }, [expanded]);

  const scrubReadout = useMemo(() => {
    if (!expanded || scrubXNorm == null || !resolveScrub) return null;
    return resolveScrub(scrubXNorm, zoom);
  }, [expanded, scrubXNorm, resolveScrub, zoom]);

  const updateZoomAnchored = (nextRaw: number) => {
    const next = clampZoom(nextRaw);
    const scroller = scrollRef.current;
    if (!scroller) {
      setZoom(next);
      return;
    }
    const prevWidth = scroller.scrollWidth;
    const centerFrac =
      prevWidth > 0 ? (scroller.scrollLeft + scroller.clientWidth / 2) / prevWidth : 0.5;
    setZoom(next);
    requestAnimationFrame(() => {
      const el = scrollRef.current;
      if (!el) return;
      const targetLeft = centerFrac * el.scrollWidth - el.clientWidth / 2;
      el.scrollLeft = Math.max(0, targetLeft);
    });
  };

  const clientXToPlotNorm = (clientX: number): number | null => {
    const canvas = canvasRef.current;
    if (!canvas) return null;
    const rect = canvas.getBoundingClientRect();
    if (rect.width <= 0) return null;
    const viewXFrac = (clientX - rect.left) / rect.width;
    const span = Math.max(0.01, plotRightFrac - plotLeftFrac);
    return Math.max(0, Math.min(1, (viewXFrac - plotLeftFrac) / span));
  };

  const handlePointerDown = (e: ReactPointerEvent<HTMLDivElement>) => {
    if (!resolveScrub) return;
    if (e.pointerType === "mouse" && e.button !== 0) return;
    pointerDownRef.current = { id: e.pointerId, startX: e.clientX, moved: false };
    const norm = clientXToPlotNorm(e.clientX);
    if (norm != null) setScrubXNorm(norm);
  };

  const handlePointerMove = (e: ReactPointerEvent<HTMLDivElement>) => {
    if (!resolveScrub) return;
    if (e.pointerType === "mouse") {
      if (e.buttons === 1 || pointerDownRef.current) {
        const norm = clientXToPlotNorm(e.clientX);
        if (norm != null) setScrubXNorm(norm);
      }
      return;
    }
    if (pointerDownRef.current && pointerDownRef.current.id === e.pointerId) {
      if (Math.abs(e.clientX - pointerDownRef.current.startX) > 6) {
        pointerDownRef.current.moved = true;
      }
      if (zoom === 1 || !pointerDownRef.current.moved) {
        const norm = clientXToPlotNorm(e.clientX);
        if (norm != null) setScrubXNorm(norm);
      }
    }
  };

  const handlePointerUp = () => {
    pointerDownRef.current = null;
  };

  const handleTouchStart = (e: ReactTouchEvent<HTMLDivElement>) => {
    if (e.touches.length === 2) {
      const dx = e.touches[0].clientX - e.touches[1].clientX;
      const dy = e.touches[0].clientY - e.touches[1].clientY;
      pinchStartRef.current = { dist: Math.hypot(dx, dy), zoom };
    }
  };

  const handleTouchMove = (e: ReactTouchEvent<HTMLDivElement>) => {
    if (e.touches.length === 2 && pinchStartRef.current && pinchStartRef.current.dist > 10) {
      const dx = e.touches[0].clientX - e.touches[1].clientX;
      const dy = e.touches[0].clientY - e.touches[1].clientY;
      const curDist = Math.hypot(dx, dy);
      const scale = curDist / pinchStartRef.current.dist;
      updateZoomAnchored(pinchStartRef.current.zoom * scale);
    }
  };

  const handleTouchEnd = (e: ReactTouchEvent<HTMLDivElement>) => {
    if (e.touches.length < 2) {
      pinchStartRef.current = null;
    }
  };

  const handleWheel = (e: ReactWheelEvent<HTMLDivElement>) => {
    if (!e.ctrlKey && !e.metaKey && Math.abs(e.deltaY) < Math.abs(e.deltaX)) {
      return;
    }
    if (e.ctrlKey || e.metaKey || zoom > 1) {
      e.preventDefault();
      const factor = e.deltaY < 0 ? 1.25 : 0.8;
      updateZoomAnchored(zoom * factor);
    }
  };

  return (
    <>
      <div
        className="expandable-chart-box"
        role="button"
        tabIndex={0}
        aria-label={`Expand ${title} chart`}
        onClick={() => setExpanded(true)}
        onKeyDown={(e) => {
          if (e.key === "Enter" || e.key === " ") {
            e.preventDefault();
            setExpanded(true);
          }
        }}
      >
        <button
          type="button"
          className="secondary expandable-chart-btn"
          aria-label={`Expand ${title}`}
          title="Tap to expand & zoom"
          onClick={(e) => {
            e.stopPropagation();
            setExpanded(true);
          }}
        >
          <Maximize2 size={13} />
        </button>
        {children({ expanded: false, zoom: 1, compact })}
      </div>

      {expanded &&
        createPortal(
          <div
            className="chart-modal-backdrop"
            role="dialog"
            aria-modal="true"
            aria-label={title}
            onClick={closeModal}
          >
            <div className="chart-modal-sheet" onClick={(e) => e.stopPropagation()}>
              <div className="chart-modal-header">
                <div style={{ minWidth: 0 }}>
                  <strong style={{ fontSize: 15, display: "block" }}>{title}</strong>
                  {subtitle && (
                    <span className="muted" style={{ fontSize: 12 }}>
                      {subtitle}
                    </span>
                  )}
                </div>
                <button
                  type="button"
                  className="secondary coach-icon-btn"
                  aria-label="Close expanded chart"
                  onClick={closeModal}
                >
                  <X size={17} />
                </button>
              </div>

              <div className="chart-modal-toolbar">
                <div className="chart-zoom-group" role="group" aria-label="X-Axis Zoom">
                  {ZOOM_PRESETS.map((preset) => (
                    <button
                      key={preset}
                      type="button"
                      className={`chart-zoom-btn ${Math.abs(zoom - preset) < 0.05 ? "active" : ""}`}
                      onClick={() => updateZoomAnchored(preset)}
                    >
                      {preset}×
                    </button>
                  ))}
                  <button
                    type="button"
                    className="chart-zoom-btn"
                    title="Reset zoom and crosshair"
                    onClick={() => {
                      updateZoomAnchored(1);
                      setScrubXNorm(null);
                    }}
                  >
                    <RotateCcw size={12} />
                    <span>Reset</span>
                  </button>
                </div>
                <span className="muted" style={{ fontSize: 11.5 }}>
                  {zoom > 1
                    ? "Drag horizontally to pan · Tap to inspect"
                    : "Tap or drag chart to inspect · Pinch or 2×–8× to zoom"}
                </span>
              </div>

              {resolveScrub && (
                <div className="chart-scrub-bar">
                  {scrubReadout ? (
                    <>
                      <strong>{scrubReadout.primary}</strong>
                      {scrubReadout.secondary && (
                        <span className="muted">{scrubReadout.secondary}</span>
                      )}
                    </>
                  ) : (
                    <span className="muted">Tap or scrub across the chart for exact values</span>
                  )}
                </div>
              )}

              <div className="chart-modal-stage">
                {zoom > 1 && leftAxis && leftAxis.length > 0 && (
                  <div className="chart-sticky-axis left" aria-hidden="true">
                    {leftAxis.map((tick, idx) => (
                      <span
                        key={idx}
                        className="chart-sticky-tick"
                        style={{
                          top: `${tick.yFrac * 100}%`,
                          color: tick.color ?? "var(--muted)",
                        }}
                      >
                        {tick.label}
                      </span>
                    ))}
                  </div>
                )}

                {zoom > 1 && rightAxis && rightAxis.length > 0 && (
                  <div className="chart-sticky-axis right" aria-hidden="true">
                    {rightAxis.map((tick, idx) => (
                      <span
                        key={idx}
                        className="chart-sticky-tick"
                        style={{
                          top: `${tick.yFrac * 100}%`,
                          color: tick.color ?? "var(--muted)",
                        }}
                      >
                        {tick.label}
                      </span>
                    ))}
                  </div>
                )}

                <div
                  ref={scrollRef}
                  className="chart-modal-scroll"
                  style={{ touchAction: zoom > 1 ? "pan-x pinch-zoom" : "pan-y pinch-zoom" }}
                  onTouchStart={handleTouchStart}
                  onTouchMove={handleTouchMove}
                  onTouchEnd={handleTouchEnd}
                  onWheel={handleWheel}
                >
                  <div
                    ref={canvasRef}
                    className="chart-modal-canvas"
                    style={{ width: `${Math.round(zoom * 100)}%` }}
                    onPointerDown={handlePointerDown}
                    onPointerMove={handlePointerMove}
                    onPointerUp={handlePointerUp}
                    onPointerCancel={handlePointerUp}
                  >
                    {children({ expanded: true, zoom, compact })}
                    {scrubReadout && (
                      <div
                        className="chart-crosshair-line"
                        style={{ left: `${(scrubReadout.xFrac * 100).toFixed(2)}%` }}
                      />
                    )}
                  </div>
                </div>
              </div>

              {legend && <div className="chart-modal-legend">{legend}</div>}
            </div>
          </div>,
          document.body
        )}
    </>
  );
}
