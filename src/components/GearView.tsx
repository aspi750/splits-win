import { useMemo, useState, type PointerEvent as ReactPointerEvent } from "react";
import {
  AlertTriangle,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Edit3,
  Footprints,
  Plus,
  ShieldAlert,
  Sparkles,
  X,
} from "lucide-react";
import {
  classifySportFamily,
  type ActivityRecord,
  type GearForensicsSnapshot,
  type GearShoeForensicsCard,
  type GearShoeStatus,
  type MileageBand,
  type WearAlert,
} from "../types";
import { ExpandableChart } from "./ExpandableChart";

interface GearViewProps {
  snapshot: GearForensicsSnapshot | null;
  activities: ActivityRecord[];
  loading: boolean;
  error: string | null;
  onUpdateGear: (args: {
    id: string;
    name?: string | null;
    status?: string | null;
    initial_km?: number | null;
    retirement_threshold_km?: number | null;
    gate_reason?: string | null;
  }) => Promise<void>;
  onAddManualGear: (args: {
    name: string;
    status?: string | null;
    initial_km?: number | null;
    retirement_threshold_km?: number | null;
    gate_reason?: string | null;
  }) => Promise<void>;
  onNamePendingGear: (args: {
    uuid: string;
    name: string;
    status: string;
    initial_km?: number | null;
    retirement_threshold_km?: number | null;
    gate_reason?: string | null;
  }) => Promise<void>;
  onOpenRecords: () => void;
}

function mileageBandLabel(band: MileageBand): string {
  switch (band) {
    case "fresh":
      return "Fresh";
    case "mid":
      return "Mid-Life";
    case "retire_soon":
      return "Retire Soon";
    case "overdue":
      return "Overdue";
  }
}

function mileageBandTone(band: MileageBand): string {
  switch (band) {
    case "fresh":
      return "green";
    case "mid":
      return "neutral";
    case "retire_soon":
      return "amber";
    case "overdue":
      return "red";
  }
}

function wearAlertLabel(alert: WearAlert): string {
  switch (alert) {
    case "nominal":
      return "Nominal";
    case "watch":
      return "Watch";
    case "degrading":
      return "Degrading";
  }
}

function wearAlertTone(alert: WearAlert): string {
  switch (alert) {
    case "nominal":
      return "green";
    case "watch":
      return "amber";
    case "degrading":
      return "red";
  }
}

function formatDateShort(iso?: string | null): string {
  if (!iso) return "–";
  return iso.slice(0, 10);
}

function formatDelta(
  earlyVal: number | null | undefined,
  recentVal: number | null | undefined,
  decimals: number,
  unit: string
): string | null {
  if (earlyVal == null || recentVal == null) return null;
  const diff = recentVal - earlyVal;
  const sign = diff > 0 ? "+" : "";
  return `${sign}${diff.toFixed(decimals)} ${unit}`;
}

function ShoeWearForensicsChart({ card }: { card: GearShoeForensicsCard }) {
  const series = card.biomechanics.series;
  const [hoverIdx, setHoverIdx] = useState<number | null>(null);

  const chartModel = useMemo(() => {
    const W = 760;
    const H = 220;
    const padL = 48;
    const padR = 48;
    const padT = 18;
    const padB = 28;
    const plotW = W - padL - padR;
    const plotH = H - padT - padB;

    const minKm = series.length > 0 ? Math.min(...series.map((p) => p.cumulative_km)) : 0;
    const maxKmRaw = series.length > 0 ? Math.max(...series.map((p) => p.cumulative_km)) : 100;
    const maxKm = maxKmRaw > minKm ? maxKmRaw : minKm + 10;

    const gctVals = series.map((p) => p.gct_ms).filter((v): v is number => v != null);
    const gctMin = gctVals.length > 0 ? Math.floor(Math.min(...gctVals) - 6) : 200;
    const gctMaxRaw = gctVals.length > 0 ? Math.ceil(Math.max(...gctVals) + 6) : 280;
    const gctMax = gctMaxRaw > gctMin ? gctMaxRaw : gctMin + 20;

    const stanceVals = series
      .map((p) => p.left_stance_balance_pct)
      .filter((v): v is number => v != null);
    const stanceMin = stanceVals.length > 0 ? Math.min(48.0, Math.floor(Math.min(...stanceVals) - 1)) : 48.0;
    const stanceMaxRaw = stanceVals.length > 0 ? Math.max(54.5, Math.ceil(Math.max(...stanceVals) + 1)) : 55.0;
    const stanceMax = stanceMaxRaw > stanceMin ? stanceMaxRaw : stanceMin + 4;

    const xForKm = (km: number, idx: number) => {
      if (series.length <= 1) return padL + plotW / 2;
      if (maxKm > minKm) {
        return padL + ((km - minKm) / (maxKm - minKm)) * plotW;
      }
      return padL + (idx / (series.length - 1)) * plotW;
    };
    const yForGct = (ms: number) =>
      padT + plotH - ((ms - gctMin) / (gctMax - gctMin)) * plotH;
    const yForStance = (pct: number) =>
      padT + plotH - ((pct - stanceMin) / (stanceMax - stanceMin)) * plotH;

    const gctPoints = series
      .map((p, idx) =>
        p.gct_ms != null ? { x: xForKm(p.cumulative_km, idx), y: yForGct(p.gct_ms), idx, p } : null
      )
      .filter((v): v is NonNullable<typeof v> => v != null);
    const stancePoints = series
      .map((p, idx) =>
        p.left_stance_balance_pct != null
          ? {
              x: xForKm(p.cumulative_km, idx),
              y: yForStance(p.left_stance_balance_pct),
              idx,
              p,
            }
          : null
      )
      .filter((v): v is NonNullable<typeof v> => v != null);

    const gctPath = gctPoints
      .map((pt, i) => `${i === 0 ? "M" : "L"}${pt.x.toFixed(1)},${pt.y.toFixed(1)}`)
      .join(" ");
    const stancePath = stancePoints
      .map((pt, i) => `${i === 0 ? "M" : "L"}${pt.x.toFixed(1)},${pt.y.toFixed(1)}`)
      .join(" ");

    const ref528Y = yForStance(52.8);
    return {
      W,
      H,
      padL,
      padR,
      padT,
      padB,
      plotW,
      plotH,
      minKm,
      maxKm,
      gctMin,
      gctMax,
      stanceMin,
      stanceMax,
      gctPoints,
      stancePoints,
      gctPath,
      stancePath,
      ref528Y,
      xForKm,
    };
  }, [series]);

  if (series.length === 0) {
    return (
      <div className="muted" style={{ fontSize: 12.5, padding: "8px 0" }}>
        No 1Hz biomechanical points indexed for this shoe yet.
      </div>
    );
  }

  const handlePointer = (e: ReactPointerEvent<HTMLDivElement>) => {
    const rect = e.currentTarget.getBoundingClientRect();
    if (rect.width <= 0) return;
    const relX = ((e.clientX - rect.left) / rect.width) * chartModel.W;
    let bestIdx = 0;
    let bestDist = Infinity;
    series.forEach((pt, idx) => {
      const px = chartModel.xForKm(pt.cumulative_km, idx);
      const d = Math.abs(px - relX);
      if (d < bestDist) {
        bestDist = d;
        bestIdx = idx;
      }
    });
    setHoverIdx(bestIdx);
  };

  const activePoint = hoverIdx != null ? series[hoverIdx] : null;

  return (
    <div
      className="svg-chart-wrap gear-chart-wrap"
      style={{ touchAction: "pan-y" }}
      onPointerDown={handlePointer}
      onPointerMove={handlePointer}
      onPointerLeave={() => setHoverIdx(null)}
    >
      <ExpandableChart
        title={`${card.name} — Cushioning & Stance Forensics`}
        subtitle={`${series.length} runs with 1Hz biomechanics`}
        plotLeftFrac={chartModel.padL / chartModel.W}
        plotRightFrac={(chartModel.W - chartModel.padR) / chartModel.W}
        leftAxis={[0, 0.5, 1].map((frac) => {
          const v = chartModel.gctMin + frac * (chartModel.gctMax - chartModel.gctMin);
          return {
            label: `${Math.round(v)} ms`,
            yFrac: (chartModel.padT + (1 - frac) * chartModel.plotH) / chartModel.H,
            color: "var(--chart-indigo)",
          };
        })}
        rightAxis={[0, 0.5, 1].map((frac) => {
          const v = chartModel.stanceMin + frac * (chartModel.stanceMax - chartModel.stanceMin);
          return {
            label: `${v.toFixed(1)}%`,
            yFrac: (chartModel.padT + (1 - frac) * chartModel.plotH) / chartModel.H,
            color: "var(--amber)",
          };
        })}
        resolveScrub={(plotXNorm) => {
          if (series.length === 0) return null;
          const idx = Math.min(
            series.length - 1,
            Math.max(0, Math.round(plotXNorm * (series.length - 1)))
          );
          const pt = series[idx];
          const xSvg = chartModel.xForKm(pt.cumulative_km, idx);
          return {
            xFrac: xSvg / chartModel.W,
            primary: `${pt.date_string} · ${pt.cumulative_km.toFixed(1)} km`,
            secondary: [
              pt.gct_ms != null ? `GCT ${pt.gct_ms.toFixed(1)} ms` : null,
              pt.left_stance_balance_pct != null
                ? `L Stance ${pt.left_stance_balance_pct.toFixed(2)}%`
                : null,
              pt.vertical_oscillation_mm != null
                ? `VO ${pt.vertical_oscillation_mm.toFixed(1)} mm`
                : null,
            ]
              .filter(Boolean)
              .join(" · "),
          };
        }}
        legend={
          <div className="gear-chart-legend">
            <span className="gear-legend-item">
              <span className="gear-legend-swatch" style={{ background: "var(--chart-indigo)" }} />
              GCT (ms)
            </span>
            <span className="gear-legend-item">
              <span className="gear-legend-swatch" style={{ background: "var(--amber)" }} />
              Left Stance (%)
            </span>
            <span className="gear-legend-item">
              <span className="gear-legend-dash" />
              52.8% Imbalance Threshold
            </span>
          </div>
        }
      >
        {({ compact }) => {
          const axisFont = compact ? 10 : 11;
          return (
            <svg
              viewBox={`0 0 ${chartModel.W} ${chartModel.H}`}
              className="gear-forensics-svg"
              role="img"
              aria-label={`Wear forensics chart for ${card.name}`}
            >
              {[0, 0.5, 1].map((frac) => {
                const y = chartModel.padT + (1 - frac) * chartModel.plotH;
                const gctTick =
                  chartModel.gctMin + frac * (chartModel.gctMax - chartModel.gctMin);
                const stanceTick =
                  chartModel.stanceMin + frac * (chartModel.stanceMax - chartModel.stanceMin);
                return (
                  <g key={frac}>
                    <line
                      x1={chartModel.padL}
                      y1={y}
                      x2={chartModel.W - chartModel.padR}
                      y2={y}
                      stroke="var(--border)"
                      strokeWidth={1}
                    />
                    <text
                      x={chartModel.padL - 6}
                      y={y + 4}
                      textAnchor="end"
                      fontSize={axisFont}
                      fill="var(--chart-indigo)"
                    >
                      {Math.round(gctTick)}
                    </text>
                    <text
                      x={chartModel.W - chartModel.padR + 6}
                      y={y + 4}
                      textAnchor="start"
                      fontSize={axisFont}
                      fill="var(--amber)"
                    >
                      {stanceTick.toFixed(1)}%
                    </text>
                  </g>
                );
              })}

              {chartModel.ref528Y >= chartModel.padT &&
                chartModel.ref528Y <= chartModel.padT + chartModel.plotH && (
                  <g>
                    <line
                      x1={chartModel.padL}
                      y1={chartModel.ref528Y}
                      x2={chartModel.W - chartModel.padR}
                      y2={chartModel.ref528Y}
                      stroke="var(--red)"
                      strokeWidth={1.4}
                      strokeDasharray="5 4"
                    />
                    <text
                      x={chartModel.W - chartModel.padR - 4}
                      y={chartModel.ref528Y - 4}
                      textAnchor="end"
                      fontSize={10}
                      fill="var(--red)"
                    >
                      52.8% threshold
                    </text>
                  </g>
                )}

              {chartModel.gctPath && (
                <path
                  d={chartModel.gctPath}
                  fill="none"
                  stroke="var(--chart-indigo)"
                  strokeWidth={2}
                />
              )}
              {chartModel.stancePath && (
                <path
                  d={chartModel.stancePath}
                  fill="none"
                  stroke="var(--amber)"
                  strokeWidth={2}
                />
              )}

              {chartModel.gctPoints.map((pt) => (
                <circle
                  key={`gct-${pt.p.activity_id}`}
                  cx={pt.x}
                  cy={pt.y}
                  r={hoverIdx === pt.idx ? 4.5 : 2.8}
                  fill="var(--chart-indigo)"
                />
              ))}
              {chartModel.stancePoints.map((pt) => (
                <circle
                  key={`st-${pt.p.activity_id}`}
                  cx={pt.x}
                  cy={pt.y}
                  r={hoverIdx === pt.idx ? 4.5 : 2.8}
                  fill="var(--amber)"
                />
              ))}

              {hoverIdx != null && series[hoverIdx] && (
                <line
                  x1={chartModel.xForKm(series[hoverIdx].cumulative_km, hoverIdx)}
                  y1={chartModel.padT}
                  x2={chartModel.xForKm(series[hoverIdx].cumulative_km, hoverIdx)}
                  y2={chartModel.padT + chartModel.plotH}
                  stroke="var(--muted)"
                  strokeWidth={1}
                  strokeDasharray="3 3"
                />
              )}

              <text
                x={chartModel.padL}
                y={chartModel.H - 6}
                textAnchor="start"
                fontSize={axisFont}
                fill="var(--muted)"
              >
                {chartModel.minKm.toFixed(0)} km
              </text>
              <text
                x={chartModel.W - chartModel.padR}
                y={chartModel.H - 6}
                textAnchor="end"
                fontSize={axisFont}
                fill="var(--muted)"
              >
                {chartModel.maxKm.toFixed(0)} km
              </text>
            </svg>
          );
        }}
      </ExpandableChart>

      <div className="gear-chart-legend" style={{ marginTop: 6 }}>
        <span className="gear-legend-item">
          <span className="gear-legend-swatch" style={{ background: "var(--chart-indigo)" }} />
          GCT (ms)
        </span>
        <span className="gear-legend-item">
          <span className="gear-legend-swatch" style={{ background: "var(--amber)" }} />
          Left Stance (%)
        </span>
        <span className="gear-legend-item">
          <span className="gear-legend-dash" />
          52.8% threshold
        </span>
      </div>

      {activePoint && (
        <div className="chart-tooltip" style={{ top: 8, right: 42 }}>
          <strong>
            {activePoint.date_string} · {activePoint.cumulative_km.toFixed(1)} km
          </strong>
          <div>
            {activePoint.gct_ms != null ? `GCT ${activePoint.gct_ms.toFixed(1)} ms` : "GCT –"}
            {" · "}
            {activePoint.left_stance_balance_pct != null
              ? `L Stance ${activePoint.left_stance_balance_pct.toFixed(2)}%`
              : "L Stance –"}
            {activePoint.vertical_oscillation_mm != null
              ? ` · VO ${activePoint.vertical_oscillation_mm.toFixed(1)} mm`
              : ""}
          </div>
        </div>
      )}
    </div>
  );
}

export function GearView({
  snapshot,
  activities,
  loading,
  error,
  onUpdateGear,
  onAddManualGear,
  onNamePendingGear,
  onOpenRecords,
}: GearViewProps) {
  const [retiredOpen, setRetiredOpen] = useState(false);
  const [expandedForensics, setExpandedForensics] = useState<Record<string, boolean>>({});
  const [editingId, setEditingId] = useState<string | null>(null);
  const [editName, setEditName] = useState("");
  const [editInitialKm, setEditInitialKm] = useState("0");
  const [editThresholdKm, setEditThresholdKm] = useState("600");
  const [editGateReason, setEditGateReason] = useState("");
  const [savingId, setSavingId] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);

  const [addModalOpen, setAddModalOpen] = useState(false);
  const [newName, setNewName] = useState("");
  const [newStatus, setNewStatus] = useState<GearShoeStatus>("eligible");
  const [newInitialKm, setNewInitialKm] = useState("0");
  const [newThresholdKm, setNewThresholdKm] = useState("600");
  const [newGateReason, setNewGateReason] = useState("");

  const [namingCard, setNamingCard] = useState<GearShoeForensicsCard | null>(null);
  const [pendingName, setPendingName] = useState("");
  const [pendingStatus, setPendingStatus] = useState<GearShoeStatus>("eligible");
  const [pendingInitialKm, setPendingInitialKm] = useState("0");
  const [pendingThresholdKm, setPendingThresholdKm] = useState("600");
  const [pendingGateReason, setPendingGateReason] = useState("");

  const hasRunningActivities = useMemo(
    () => activities.some((a) => classifySportFamily(a.type_key) === "running"),
    [activities]
  );

  const pendingShoes = useMemo(
    () => (snapshot?.shoes ?? []).filter((s) => s.is_pending_naming),
    [snapshot]
  );
  const activeShoes = useMemo(
    () => (snapshot?.shoes ?? []).filter((s) => s.status !== "retired" && !s.is_pending_naming),
    [snapshot]
  );
  const retiredShoes = useMemo(
    () => (snapshot?.shoes ?? []).filter((s) => s.status === "retired" && !s.is_pending_naming),
    [snapshot]
  );

  const openEditor = (card: GearShoeForensicsCard) => {
    setEditingId(card.id);
    setEditName(card.name);
    setEditInitialKm(String(card.initial_km));
    setEditThresholdKm(String(card.retirement_threshold_km));
    setEditGateReason(card.gate_reason ?? "");
    setActionError(null);
  };

  const openNameModal = (card: GearShoeForensicsCard) => {
    setNamingCard(card);
    setPendingName("");
    setPendingStatus("eligible");
    setPendingInitialKm(String(card.initial_km));
    setPendingThresholdKm(String(card.retirement_threshold_km || 600));
    setPendingGateReason("");
    setActionError(null);
  };

  const handleStatusPill = async (card: GearShoeForensicsCard, status: GearShoeStatus) => {
    setSavingId(card.id);
    setActionError(null);
    try {
      await onUpdateGear({ id: card.id, status });
    } catch (err) {
      setActionError(err instanceof Error ? err.message : String(err));
    } finally {
      setSavingId(null);
    }
  };

  const handleSaveInline = async (card: GearShoeForensicsCard) => {
    const trimmed = editName.trim();
    if (!trimmed) {
      setActionError("Shoe name cannot be empty.");
      return;
    }
    const initKm = Number(editInitialKm);
    const threshKm = Number(editThresholdKm);
    setSavingId(card.id);
    setActionError(null);
    try {
      await onUpdateGear({
        id: card.id,
        name: trimmed,
        initial_km: Number.isFinite(initKm) ? Math.max(0, initKm) : card.initial_km,
        retirement_threshold_km:
          Number.isFinite(threshKm) && threshKm > 0 ? threshKm : card.retirement_threshold_km,
        gate_reason: editGateReason.trim(),
      });
      setEditingId(null);
    } catch (err) {
      setActionError(err instanceof Error ? err.message : String(err));
    } finally {
      setSavingId(null);
    }
  };

  const handleAddSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    const trimmed = newName.trim();
    if (!trimmed) {
      setActionError("Shoe name cannot be empty.");
      return;
    }
    const initKm = Number(newInitialKm);
    const threshKm = Number(newThresholdKm);
    setSavingId("__add__");
    setActionError(null);
    try {
      await onAddManualGear({
        name: trimmed,
        status: newStatus,
        initial_km: Number.isFinite(initKm) ? Math.max(0, initKm) : 0,
        retirement_threshold_km: Number.isFinite(threshKm) && threshKm > 0 ? threshKm : 600,
        gate_reason: newGateReason.trim() || null,
      });
      setAddModalOpen(false);
      setNewName("");
      setNewStatus("eligible");
      setNewInitialKm("0");
      setNewThresholdKm("600");
      setNewGateReason("");
    } catch (err) {
      setActionError(err instanceof Error ? err.message : String(err));
    } finally {
      setSavingId(null);
    }
  };

  const handleNamePendingSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!namingCard) return;
    const trimmed = pendingName.trim();
    if (!trimmed) {
      setActionError("Enter a shoe name to save.");
      return;
    }
    const initKm = Number(pendingInitialKm);
    const threshKm = Number(pendingThresholdKm);
    setSavingId(namingCard.id);
    setActionError(null);
    try {
      await onNamePendingGear({
        uuid: namingCard.uuid,
        name: trimmed,
        status: pendingStatus,
        initial_km: Number.isFinite(initKm) ? Math.max(0, initKm) : 0,
        retirement_threshold_km: Number.isFinite(threshKm) && threshKm > 0 ? threshKm : 600,
        gate_reason: pendingGateReason.trim() || null,
      });
      setNamingCard(null);
    } catch (err) {
      setActionError(err instanceof Error ? err.message : String(err));
    } finally {
      setSavingId(null);
    }
  };

  const renderShoeCard = (card: GearShoeForensicsCard) => {
    const isEditing = editingId === card.id;
    const isForensicsOpen = Boolean(expandedForensics[card.id]);
    const progressPct = Math.min(100, Math.max(0, card.wear_pct));
    const early = card.biomechanics.early_baseline;
    const recent = card.biomechanics.recent_window;
    const gctDelta = formatDelta(early?.gct_ms, recent?.gct_ms, 1, "ms");
    const voDelta = formatDelta(
      early?.vertical_oscillation_mm,
      recent?.vertical_oscillation_mm,
      1,
      "mm"
    );
    const stanceDelta = formatDelta(
      early?.left_stance_over_52_8_pct,
      recent?.left_stance_over_52_8_pct,
      1,
      "pp"
    );

    return (
      <div key={card.id} className="card gear-shoe-card">
        <div className="gear-card-top">
          <div className="gear-card-title-group">
            <div className="gear-card-name-row">
              <strong className="gear-shoe-name">{card.name}</strong>
              <span className={`pill ${mileageBandTone(card.mileage_band)}`}>
                {mileageBandLabel(card.mileage_band)}
              </span>
              {card.biomechanics.forensics_status === "ready" && (
                <span className={`pill ${wearAlertTone(card.biomechanics.wear_alert)}`}>
                  {wearAlertLabel(card.biomechanics.wear_alert)}
                </span>
              )}
              {card.includes_garmin_baseline && (
                <span className="pill neutral gear-odometer-pill">Garmin odometer</span>
              )}
            </div>
            <div className="muted gear-card-meta">
              <span>
                {card.run_count} runs
                <span className="gear-meta-forensics-full">
                  {" "}
                  ({card.biomechanics.session_count} with 1Hz forensics)
                </span>
              </span>
              {card.includes_garmin_baseline && (
                <span className="gear-odometer-meta">· Garmin odometer</span>
              )}
              {card.last_used_date && <span>· Last run {formatDateShort(card.last_used_date)}</span>}
              {card.most_recent_run_title && <span>· {card.most_recent_run_title}</span>}
            </div>
          </div>

          <div className="gear-card-actions">
            <div className="gear-status-pills" role="group" aria-label={`Status for ${card.name}`}>
              {(["eligible", "gated", "retired"] as const).map((st) => (
                <button
                  key={st}
                  type="button"
                  disabled={savingId === card.id}
                  className={`gear-status-pill ${card.status === st ? `active ${st}` : ""}`}
                  onClick={() => void handleStatusPill(card, st)}
                >
                  {st === "eligible" ? "Eligible" : st === "gated" ? "Gated" : "Retired"}
                </button>
              ))}
            </div>
            <button
              type="button"
              className="secondary gear-icon-btn"
              onClick={() => (isEditing ? setEditingId(null) : openEditor(card))}
              title="Edit shoe metadata"
              aria-label={`Edit ${card.name}`}
            >
              <Edit3 size={14} />
            </button>
          </div>
        </div>

        <div className="gear-progress-block">
          <div className="gear-progress-header">
            <span className="gear-km-readout">
              <strong>{card.total_km.toFixed(1)}</strong> /{" "}
              {card.retirement_threshold_km.toFixed(0)} km
              {card.initial_km > 0 && (
                <span className="muted"> ({card.initial_km.toFixed(1)} initial)</span>
              )}
            </span>
            <span className="muted">{card.wear_pct.toFixed(0)}%</span>
          </div>
          <div className="gear-progress-track">
            <div
              className={`gear-progress-fill ${card.mileage_band}`}
              style={{ width: `${progressPct}%` }}
            />
          </div>
        </div>

        {card.gate_reason && (
          <div className="gear-gate-note">
            <ShieldAlert size={13} />
            <span>{card.gate_reason}</span>
          </div>
        )}

        {card.biomechanics.alert_reasons.length > 0 && (
          <div className={`gear-alert-list ${card.biomechanics.wear_alert}`}>
            {card.biomechanics.alert_reasons.map((reason, i) => (
              <div key={i} className="gear-alert-reason">
                <AlertTriangle size={13} />
                <span>{reason}</span>
              </div>
            ))}
          </div>
        )}

        {isEditing && (
          <div className="gear-inline-editor">
            <div className="gear-editor-grid">
              <label>
                <span>Shoe Name</span>
                <input
                  type="text"
                  value={editName}
                  onChange={(e) => setEditName(e.target.value)}
                />
              </label>
              <label>
                <span>Initial km offset</span>
                <input
                  type="number"
                  min={0}
                  step="0.1"
                  value={editInitialKm}
                  onChange={(e) => setEditInitialKm(e.target.value)}
                />
              </label>
              <label>
                <span>Retirement threshold (km)</span>
                <input
                  type="number"
                  min={50}
                  step="10"
                  value={editThresholdKm}
                  onChange={(e) => setEditThresholdKm(e.target.value)}
                />
              </label>
              <label>
                <span>Gate / rotation note</span>
                <input
                  type="text"
                  placeholder="Optional reason or terrain note"
                  value={editGateReason}
                  onChange={(e) => setEditGateReason(e.target.value)}
                />
              </label>
            </div>
            <div className="gear-editor-actions">
              <button
                type="button"
                className="secondary"
                onClick={() => setEditingId(null)}
              >
                Cancel
              </button>
              <button
                type="button"
                className="primary"
                disabled={savingId === card.id}
                onClick={() => void handleSaveInline(card)}
              >
                {savingId === card.id ? "Saving…" : "Save Changes"}
              </button>
            </div>
          </div>
        )}

        <div className="gear-forensics-toggle-row">
          <button
            type="button"
            className="gear-forensics-toggle"
            onClick={() =>
              setExpandedForensics((prev) => ({ ...prev, [card.id]: !prev[card.id] }))
            }
          >
            {isForensicsOpen ? <ChevronDown size={15} /> : <ChevronRight size={15} />}
            <span>Wear Forensics</span>
            <span className="muted" style={{ fontWeight: 400 }}>
              {card.biomechanics.forensics_status === "building_baseline"
                ? `Building baseline (${card.biomechanics.session_count}/4)`
                : `${card.biomechanics.session_count} 1Hz runs · ${wearAlertLabel(card.biomechanics.wear_alert)}`}
            </span>
          </button>
        </div>

        {isForensicsOpen && (
          <div className="gear-forensics-panel">
            {card.biomechanics.forensics_status === "building_baseline" ? (
              <div className="muted" style={{ fontSize: 12.5, marginBottom: 8 }}>
                Building baseline: at least 4 runs with 1Hz running dynamics are required to score
                cushioning degradation (currently {card.biomechanics.session_count}/4).
              </div>
            ) : (
              <div className="gear-delta-grid">
                <div className="gear-delta-box">
                  <span className="gear-delta-label">Early vs Recent GCT</span>
                  <strong>
                    {early?.gct_ms != null ? `${early.gct_ms.toFixed(1)}` : "–"} →{" "}
                    {recent?.gct_ms != null ? `${recent.gct_ms.toFixed(1)} ms` : "–"}
                  </strong>
                  {gctDelta && <span className="muted">Δ {gctDelta}</span>}
                </div>
                <div className="gear-delta-box">
                  <span className="gear-delta-label">Left Stance &gt; 52.8%</span>
                  <strong>
                    {early?.left_stance_over_52_8_pct != null
                      ? `${early.left_stance_over_52_8_pct.toFixed(1)}%`
                      : "–"}{" "}
                    →{" "}
                    {recent?.left_stance_over_52_8_pct != null
                      ? `${recent.left_stance_over_52_8_pct.toFixed(1)}%`
                      : "–"}
                  </strong>
                  {stanceDelta && <span className="muted">Δ {stanceDelta}</span>}
                </div>
                <div className="gear-delta-box">
                  <span className="gear-delta-label">Vertical Oscillation</span>
                  <strong>
                    {early?.vertical_oscillation_mm != null
                      ? `${early.vertical_oscillation_mm.toFixed(1)}`
                      : "–"}{" "}
                    →{" "}
                    {recent?.vertical_oscillation_mm != null
                      ? `${recent.vertical_oscillation_mm.toFixed(1)} mm`
                      : "–"}
                  </strong>
                  {voDelta && <span className="muted">Δ {voDelta}</span>}
                </div>
              </div>
            )}
            <ShoeWearForensicsChart card={card} />
          </div>
        )}
      </div>
    );
  };

  return (
    <div className="gear-view">
      <div className="gear-header">
        <div>
          <h2 className="gear-title-full">Gear &amp; Shoe Wear Forensics</h2>
          <h2 className="gear-title-compact">Gear &amp; Shoe Wear</h2>
          <p className="muted gear-subtitle" style={{ margin: "4px 0 0", fontSize: 13 }}>
            Rotation eligibility, post-baseline mileage tracking &amp; offline 1Hz cushioning
            degradation alerts.
          </p>
        </div>
        <button
          type="button"
          className="primary gear-add-btn"
          onClick={() => {
            setActionError(null);
            setAddModalOpen(true);
          }}
        >
          <Plus size={15} />
          <span className="gear-add-label-full">Add Shoe</span>
          <span className="gear-add-label-compact">Add</span>
        </button>
      </div>

      {snapshot?.gear_sync_unavailable_reason && (
        <div className="gear-banner warning">
          <AlertTriangle size={16} />
          <span>{snapshot.gear_sync_unavailable_reason}</span>
        </div>
      )}

      {snapshot && snapshot.indexed_fit_count === 0 && hasRunningActivities && (
        <div className="gear-banner info">
          <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
            <Sparkles size={16} />
            <span>Sync Records to index historical .FIT gear</span>
          </div>
          <button type="button" className="secondary" onClick={onOpenRecords}>
            Open Records
          </button>
        </div>
      )}

      {(error || actionError) && (
        <div className="gear-banner error">
          <AlertTriangle size={16} />
          <span>{actionError || error}</span>
        </div>
      )}

      <div className="gear-kpi-strip">
        <div className="card gear-kpi-card">
          <span className="muted gear-kpi-label">
            <span className="gear-kpi-label-full">Eligible / Gated</span>
            <span className="gear-kpi-label-compact">Eligible / Gated</span>
          </span>
          <strong className="gear-kpi-value">
            {snapshot?.eligible_count ?? 0} / {snapshot?.gated_count ?? 0}
          </strong>
        </div>
        <div className="card gear-kpi-card">
          <span className="muted gear-kpi-label">
            <span className="gear-kpi-label-full">Total Logged km</span>
            <span className="gear-kpi-label-compact">Logged km</span>
          </span>
          <strong className="gear-kpi-value">
            {(snapshot?.total_logged_km ?? 0).toFixed(1)} km
          </strong>
        </div>
        <div className="card gear-kpi-card">
          <span className="muted gear-kpi-label">
            <span className="gear-kpi-label-full">Active Alerts</span>
            <span className="gear-kpi-label-compact">Alerts</span>
          </span>
          <strong
            className={`gear-kpi-value ${
              (snapshot?.active_alert_count ?? 0) > 0 ? "alert" : ""
            }`}
          >
            {snapshot?.active_alert_count ?? 0}
          </strong>
        </div>
      </div>

      {loading && !snapshot && (
        <div className="card" style={{ padding: 20 }}>
          <span className="muted">Loading shoe rotation &amp; wear forensics…</span>
        </div>
      )}

      {pendingShoes.length > 0 && (
        <section className="gear-section">
          <div className="gear-section-header">
            <h3>New Gear Detected</h3>
            <span className="pill amber">{pendingShoes.length} pending</span>
          </div>
          <div className="gear-pending-list">
            {pendingShoes.map((card) => (
              <div key={card.id} className="card gear-pending-card">
                <div className="gear-pending-info">
                  <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
                    <code className="gear-uuid-chip">{card.uuid.slice(0, 8)}</code>
                    <strong>{card.name}</strong>
                  </div>
                  <div className="muted" style={{ fontSize: 12.5, marginTop: 4 }}>
                    {card.run_count} {card.run_count === 1 ? "run" : "runs"} ·{" "}
                    {card.logged_km.toFixed(1)} km · Latest {formatDateShort(card.last_used_date)}
                  </div>
                </div>
                <button
                  type="button"
                  className="primary"
                  onClick={() => openNameModal(card)}
                >
                  Name Shoe
                </button>
              </div>
            ))}
          </div>
        </section>
      )}

      <section className="gear-section">
        <div className="gear-section-header">
          <h3>Active Rotation</h3>
          <span className="muted" style={{ fontSize: 12.5 }}>
            {activeShoes.length} {activeShoes.length === 1 ? "shoe" : "shoes"}
          </span>
        </div>
        {activeShoes.length === 0 ? (
          <div className="card gear-empty-state">
            <Footprints size={22} className="muted" />
            <div>
              <strong>No active shoes in rotation</strong>
              <p className="muted" style={{ margin: "4px 0 0", fontSize: 13 }}>
                Sync Garmin activities with `.FIT` gear data or add a shoe manually to start
                tracking wear forensics.
              </p>
            </div>
          </div>
        ) : (
          <div className="gear-cards-list">{activeShoes.map(renderShoeCard)}</div>
        )}
      </section>

      {retiredShoes.length > 0 && (
        <section className="gear-section">
          <button
            type="button"
            className="gear-retired-toggle"
            onClick={() => setRetiredOpen((v) => !v)}
          >
            {retiredOpen ? <ChevronDown size={16} /> : <ChevronRight size={16} />}
            <span>Retired Shoes ({retiredShoes.length})</span>
          </button>
          {retiredOpen && (
            <div className="gear-cards-list" style={{ marginTop: 10 }}>
              {retiredShoes.map(renderShoeCard)}
            </div>
          )}
        </section>
      )}

      {addModalOpen && (
        <div className="gear-modal-backdrop" onClick={() => setAddModalOpen(false)}>
          <div className="card gear-modal" onClick={(e) => e.stopPropagation()}>
            <div className="gear-modal-header">
              <h3>Add Shoe</h3>
              <button
                type="button"
                className="secondary gear-icon-btn"
                onClick={() => setAddModalOpen(false)}
              >
                <X size={15} />
              </button>
            </div>
            <form onSubmit={(e) => void handleAddSubmit(e)} className="gear-modal-form">
              <label>
                <span>Shoe Name</span>
                <input
                  type="text"
                  required
                  placeholder="e.g. ASICS Superblast 3"
                  value={newName}
                  onChange={(e) => setNewName(e.target.value)}
                />
              </label>
              <div className="gear-editor-grid">
                <label>
                  <span>Status</span>
                  <select
                    value={newStatus}
                    onChange={(e) => setNewStatus(e.target.value as GearShoeStatus)}
                  >
                    <option value="eligible">Eligible</option>
                    <option value="gated">Gated</option>
                    <option value="retired">Retired</option>
                  </select>
                </label>
                <label>
                  <span>Initial km</span>
                  <input
                    type="number"
                    min={0}
                    step="0.1"
                    value={newInitialKm}
                    onChange={(e) => setNewInitialKm(e.target.value)}
                  />
                </label>
                <label>
                  <span>Retirement Threshold (km)</span>
                  <input
                    type="number"
                    min={50}
                    step="10"
                    value={newThresholdKm}
                    onChange={(e) => setNewThresholdKm(e.target.value)}
                  />
                </label>
                <label>
                  <span>Gate / Rotation Note</span>
                  <input
                    type="text"
                    placeholder="Optional"
                    value={newGateReason}
                    onChange={(e) => setNewGateReason(e.target.value)}
                  />
                </label>
              </div>
              <div className="gear-editor-actions">
                <button
                  type="button"
                  className="secondary"
                  onClick={() => setAddModalOpen(false)}
                >
                  Cancel
                </button>
                <button type="submit" className="primary" disabled={savingId === "__add__"}>
                  <CheckCircle2 size={15} />
                  <span>{savingId === "__add__" ? "Adding…" : "Add Shoe"}</span>
                </button>
              </div>
            </form>
          </div>
        </div>
      )}

      {namingCard && (
        <div className="gear-modal-backdrop" onClick={() => setNamingCard(null)}>
          <div className="card gear-modal" onClick={(e) => e.stopPropagation()}>
            <div className="gear-modal-header">
              <div>
                <h3>Name Detected Shoe</h3>
                <div className="muted" style={{ fontSize: 12, marginTop: 2 }}>
                  Garmin UUID <code className="gear-uuid-chip">{namingCard.uuid.slice(0, 8)}</code> ·{" "}
                  {namingCard.run_count} runs ({namingCard.logged_km.toFixed(1)} km)
                </div>
              </div>
              <button
                type="button"
                className="secondary gear-icon-btn"
                onClick={() => setNamingCard(null)}
              >
                <X size={15} />
              </button>
            </div>
            <form onSubmit={(e) => void handleNamePendingSubmit(e)} className="gear-modal-form">
              <label>
                <span>Shoe Name</span>
                <input
                  type="text"
                  required
                  autoFocus
                  placeholder="e.g. Nike Pegasus 41"
                  value={pendingName}
                  onChange={(e) => setPendingName(e.target.value)}
                />
              </label>
              <div className="gear-editor-grid">
                <label>
                  <span>Status</span>
                  <select
                    value={pendingStatus}
                    onChange={(e) => setPendingStatus(e.target.value as GearShoeStatus)}
                  >
                    <option value="eligible">Eligible</option>
                    <option value="gated">Gated</option>
                    <option value="retired">Retired</option>
                  </select>
                </label>
                <label>
                  <span>Initial km</span>
                  <input
                    type="number"
                    min={0}
                    step="0.1"
                    value={pendingInitialKm}
                    onChange={(e) => setPendingInitialKm(e.target.value)}
                  />
                </label>
                <label>
                  <span>Retirement Threshold (km)</span>
                  <input
                    type="number"
                    min={50}
                    step="10"
                    value={pendingThresholdKm}
                    onChange={(e) => setPendingThresholdKm(e.target.value)}
                  />
                </label>
                <label>
                  <span>Gate / Rotation Note</span>
                  <input
                    type="text"
                    placeholder="Optional"
                    value={pendingGateReason}
                    onChange={(e) => setPendingGateReason(e.target.value)}
                  />
                </label>
              </div>
              <div className="gear-editor-actions">
                <button
                  type="button"
                  className="secondary"
                  onClick={() => setNamingCard(null)}
                >
                  Cancel
                </button>
                <button
                  type="submit"
                  className="primary"
                  disabled={savingId === namingCard.id}
                >
                  <CheckCircle2 size={15} />
                  <span>{savingId === namingCard.id ? "Saving…" : "Save Shoe"}</span>
                </button>
              </div>
            </form>
          </div>
        </div>
      )}
    </div>
  );
}
