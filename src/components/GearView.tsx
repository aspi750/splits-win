import { useMemo, useState } from "react";
import {
  AlertTriangle,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Edit3,
  Footprints,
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
} from "../types";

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

function formatDateShort(iso?: string | null): string {
  if (!iso) return "–";
  return iso.slice(0, 10);
}

export function GearView({
  snapshot,
  activities,
  loading,
  error,
  onUpdateGear,
  onNamePendingGear,
  onOpenRecords,
}: GearViewProps) {
  const [retiredOpen, setRetiredOpen] = useState(false);
  const [editingId, setEditingId] = useState<string | null>(null);
  const [editName, setEditName] = useState("");
  const [editInitialKm, setEditInitialKm] = useState("0");
  const [editThresholdKm, setEditThresholdKm] = useState("600");
  const [editGateReason, setEditGateReason] = useState("");
  const [savingId, setSavingId] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);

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
    const progressPct = Math.min(100, Math.max(0, card.wear_pct));

    return (
      <div key={card.id} className="card gear-shoe-card">
        <div className="gear-card-top">
          <div className="gear-card-title-group">
            <div className="gear-card-name-row">
              <strong className="gear-shoe-name">{card.name}</strong>
              <span className={`pill ${mileageBandTone(card.mileage_band)}`}>
                {mileageBandLabel(card.mileage_band)}
              </span>
              {card.includes_garmin_baseline && (
                <span className="pill neutral gear-odometer-pill">Garmin odometer</span>
              )}
            </div>
            <div className="muted gear-card-meta">
              <span>
                {card.run_count} {card.run_count === 1 ? "run" : "runs"}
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
      </div>
    );
  };

  return (
    <div className="gear-view">
      <div className="gear-header">
        <div>
          <h2 className="gear-title-full">Gear &amp; Shoe Rotation</h2>
          <h2 className="gear-title-compact">Gear</h2>
          <p className="muted gear-subtitle" style={{ margin: "4px 0 0", fontSize: 13 }}>
            Rotation eligibility, post-baseline mileage tracking &amp; retirement alerts.
          </p>
        </div>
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
          <span className="muted">Loading shoe rotation &amp; mileage…</span>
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
            <div style={{ flex: 1 }}>
              <strong>No active shoes in rotation</strong>
              <p className="muted" style={{ margin: "4px 0 0", fontSize: 13 }}>
                {pendingShoes.length > 0
                  ? "Name the detected Garmin shoe(s) above to add them to your active rotation. Shoes are detected automatically from Garmin .FIT files once assigned in Garmin Connect and synced."
                  : "Shoes are detected automatically from Garmin .FIT files once you assign them to a run in Garmin Connect and sync, or when you index historical .FIT files via Records."}
              </p>
            </div>
            {snapshot && snapshot.indexed_fit_count === 0 && (
              <button type="button" className="primary" onClick={onOpenRecords}>
                Open Records
              </button>
            )}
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
