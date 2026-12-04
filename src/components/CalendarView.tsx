import { useEffect, useMemo, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { save } from "@tauri-apps/plugin-dialog";
import {
  Activity as ActivityIcon,
  Calendar as CalendarIcon,
  ChevronLeft,
  ChevronRight,
  Clock,
  Download,
  Edit3,
  Heart,
  MessageSquare,
  RefreshCw,
  Ruler,
  ShieldAlert,
  Sparkles,
  X,
} from "lucide-react";
import {
  classifySportFamily,
  type ActivityRecord,
  type CalendarDataPayload,
  type CalendarOutcomeEntry,
  type DailyLoadPoint,
  type PlanSession,
  type WorkoutExportPayload,
} from "../types";

export type CalendarViewMode = "month" | "two_weeks";
export type PlannedSessionStatus = "Completed" | "Upcoming" | "Adapted" | "Missed";

const RUN_TYPOLOGY_OPTIONS: { value: string; label: string }[] = [
  { value: "run_walk_reentry", label: "Run-Walk Re-entry" },
  { value: "easy_aerobic", label: "Easy Aerobic (Z2)" },
  { value: "long_run", label: "Long Run" },
  { value: "hill_work", label: "Hill Work" },
  { value: "tempo_vt2", label: "Tempo (VT2)" },
  { value: "speed_intervals", label: "Speed Intervals (Z4/Z5)" },
  { value: "trail_run", label: "Trail Run" },
  { value: "cross_train_aerobic", label: "Aerobic Cross-Training" },
  { value: "strength", label: "Strength Training" },
  { value: "mobility_recovery", label: "Mobility & Recovery" },
];

const FIT_USB_HELPER_NOTE =
  "Copy to GARMIN/NEWFILES/ over USB — Garmin Connect does not import workout .FIT files.";

interface CalendarViewProps {
  data: CalendarDataPayload | null;
  loading: boolean;
  error: string | null;
  onRefresh: () => Promise<void>;
  onOpenActivity: (garminId: number) => void;
  onAskCoachSwap: (session: PlanSession) => void;
  onPlanMutated: () => Promise<void>;
}

function isAndroidRuntime(): boolean {
  if (typeof navigator === "undefined") return false;
  return /android/i.test(navigator.userAgent);
}

function isRunningTypology(typeStr: string): boolean {
  return [
    "run_walk_reentry",
    "easy_aerobic",
    "long_run",
    "hill_work",
    "tempo_vt2",
    "speed_intervals",
    "trail_run",
  ].includes(typeStr);
}

function typologyDisplayName(typeStr: string): string {
  return RUN_TYPOLOGY_OPTIONS.find((o) => o.value === typeStr)?.label ?? typeStr.replace(/_/g, " ");
}

function resolvedSessionTitle(session: PlanSession): string {
  const t = session.title?.trim();
  if (t) return t;
  const p = session.purpose?.trim();
  if (p) return p;
  return typologyDisplayName(session.type);
}

function resolvedSessionNotes(session: PlanSession): string | null {
  const n = session.notes?.trim();
  if (n) return n;
  const t = session.title?.trim();
  const p = session.purpose?.trim();
  if (t && p && p.toLowerCase() !== t.toLowerCase()) return p;
  return null;
}

function toIsoDateLocal(d: Date): string {
  const y = d.getFullYear();
  const m = String(d.getMonth() + 1).padStart(2, "0");
  const day = String(d.getDate()).padStart(2, "0");
  return `${y}-${m}-${day}`;
}

function parseIsoDateLocal(s: string): Date {
  const [y, m, d] = s.split("-").map(Number);
  if (!y || !m || !d) return new Date();
  return new Date(y, m - 1, d);
}

function addDaysLocal(d: Date, days: number): Date {
  const copy = new Date(d.getFullYear(), d.getMonth(), d.getDate() + days);
  return copy;
}

function startOfIsoWeek(d: Date): Date {
  const day = d.getDay(); // 0=Sun..6=Sat
  const offsetFromMon = (day + 6) % 7;
  return addDaysLocal(d, -offsetFromMon);
}

function buildDisplayWeeks(anchorDate: Date, mode: CalendarViewMode): Date[][] {
  if (mode === "two_weeks") {
    const mon = startOfIsoWeek(anchorDate);
    return [0, 1].map((w) => Array.from({ length: 7 }, (_, i) => addDaysLocal(mon, w * 7 + i)));
  }

  const firstOfMonth = new Date(anchorDate.getFullYear(), anchorDate.getMonth(), 1);
  const lastOfMonth = new Date(anchorDate.getFullYear(), anchorDate.getMonth() + 1, 0);
  const gridStart = startOfIsoWeek(firstOfMonth);
  const lastMon = startOfIsoWeek(lastOfMonth);
  const diffDays = Math.round((lastMon.getTime() - gridStart.getTime()) / 86_400_000) + 7;
  const weekCount = Math.max(4, Math.min(6, Math.round(diffDays / 7)));
  return Array.from({ length: weekCount }, (_, w) =>
    Array.from({ length: 7 }, (_, i) => addDaysLocal(gridStart, w * 7 + i))
  );
}

function resolveSessionStatus(
  session: PlanSession,
  dayActivities: ActivityRecord[],
  outcomes: CalendarOutcomeEntry[],
  todayAdaptedTarget: CalendarDataPayload["today_adapted_target"],
  todayKey: string
): PlannedSessionStatus {
  const outcomeMatch = [...outcomes]
    .reverse()
    .find((e) => e.session_id === session.id || e.date === session.date);
  if (outcomeMatch) {
    const o = outcomeMatch.outcome.toLowerCase();
    if (o === "modified" || o === "swapped") return "Adapted";
    if (o === "cancelled") return "Missed";
  }

  const completed = isRunningTypology(session.type)
    ? dayActivities.some((a) => classifySportFamily(a.type_key) === "running")
    : dayActivities.length > 0;
  if (completed) return "Completed";

  if (session.date === todayKey && todayAdaptedTarget?.evaluation_date === todayKey) {
    const dec = (todayAdaptedTarget.prescription?.decision ?? "").toUpperCase();
    if (dec === "ADAPTED_RUN" || dec === "CROSS_TRAIN" || dec === "REST_DECOMPRESSION") {
      return "Adapted";
    }
  }

  if (session.date < todayKey) return "Missed";
  return "Upcoming";
}

function statusColors(status: PlannedSessionStatus): { color: string; bg: string; border: string } {
  switch (status) {
    case "Completed":
    case "Upcoming":
      return {
        color: "var(--accent-primary)",
        bg: "var(--accent-soft-bg)",
        border: "var(--accent-border)",
      };
    case "Adapted":
      return {
        color: "var(--amber)",
        bg: "var(--amber-soft-bg)",
        border: "var(--amber)",
      };
    case "Missed":
      return {
        color: "var(--red)",
        bg: "var(--red-soft-bg)",
        border: "var(--red)",
      };
  }
}

function sportPillColor(typeKey: string): string {
  switch (classifySportFamily(typeKey)) {
    case "running":
      return "var(--accent-primary)";
    case "swimming":
      return "var(--chart-blue)";
    case "cycling":
      return "var(--amber)";
    case "strength_hiit":
      return "var(--chart-purple)";
    default:
      return "var(--chart-teal)";
  }
}

function formatRange(vals: number[], unit: string, decimals: number): string {
  const pos = vals.filter((v) => v > 0 && Number.isFinite(v));
  if (pos.length === 0) return "Open";
  const fmt = (v: number) => (decimals === 0 ? `${Math.round(v)}` : v.toFixed(decimals));
  const lo = Math.min(...pos);
  const hi = Math.max(...pos);
  if (Math.abs(hi - lo) > 0.05) return `${fmt(lo)}–${fmt(hi)} ${unit}`;
  return `${fmt(lo)} ${unit}`;
}

function formatDurationCompact(sec: number): string {
  const mins = Math.round(sec / 60);
  if (mins >= 60) {
    return `${Math.floor(mins / 60)}h ${mins % 60}m`;
  }
  return `${mins} min`;
}

function resolveEligibleShoeForSession(
  session: PlanSession,
  eligibleShoes: string[]
): string | null {
  if (!isRunningTypology(session.type)) return null;
  if (eligibleShoes.length > 0) {
    for (const c of session.shoe_constraints) {
      const trimmed = c.trim().toLowerCase();
      if (!trimmed) continue;
      const match = eligibleShoes.find((s) => s.trim().toLowerCase() === trimmed);
      if (match) return match;
    }
    return eligibleShoes[0];
  }
  return session.shoe_constraints.find((s) => s.trim().length > 0) ?? null;
}

function decodeBase64ToBytes(b64: string): Uint8Array {
  const bin = atob(b64);
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) {
    out[i] = bin.charCodeAt(i);
  }
  return out;
}

async function deliverExportedFile(
  command: "export_session_ics" | "export_plan_ics" | "export_session_fit",
  args: Record<string, unknown>,
  ext: "ics" | "fit",
  filterLabel: string
): Promise<string> {
  if (!isAndroidRuntime()) {
    const preview = await invoke<WorkoutExportPayload>(command, { ...args, targetPath: null });
    try {
      const targetPath = await save({
        defaultPath: preview.filename,
        filters: [{ name: filterLabel, extensions: [ext] }],
      });
      if (!targetPath) return "cancelled";
      const written = await invoke<WorkoutExportPayload>(command, { ...args, targetPath });
      return `Saved ${written.saved_path ?? written.filename}`;
    } catch {
      // Fallback for non-Tauri preview browser
      const bytes = decodeBase64ToBytes(preview.content_base64);
      const blob = new Blob([bytes.buffer as ArrayBuffer], { type: preview.mime_type });
      const url = URL.createObjectURL(blob);
      const a = document.createElement("a");
      a.href = url;
      a.download = preview.filename;
      a.click();
      URL.revokeObjectURL(url);
      return `Downloaded ${preview.filename}`;
    }
  }

  // Android / mobile share or download fallback
  const payload = await invoke<WorkoutExportPayload>(command, { ...args, targetPath: null });
  const bytes = decodeBase64ToBytes(payload.content_base64);
  const file = new File([bytes.buffer as ArrayBuffer], payload.filename, {
    type: payload.mime_type,
  });
  if (typeof navigator !== "undefined" && navigator.canShare && navigator.canShare({ files: [file] })) {
    await navigator.share({ files: [file], title: payload.filename });
    return `Shared ${payload.filename}`;
  }
  const blob = new Blob([bytes.buffer as ArrayBuffer], { type: payload.mime_type });
  const url = URL.createObjectURL(blob);
  const a = document.createElement("a");
  a.href = url;
  a.download = payload.filename;
  a.click();
  URL.revokeObjectURL(url);
  return `Downloaded ${payload.filename}`;
}

export function CalendarView({
  data,
  loading,
  error,
  onRefresh,
  onOpenActivity,
  onAskCoachSwap,
  onPlanMutated,
}: CalendarViewProps) {
  const [isFoldedPhone, setIsFoldedPhone] = useState<boolean>(() =>
    typeof window !== "undefined" ? window.innerWidth <= 520 : false
  );
  const [viewMode, setViewMode] = useState<CalendarViewMode>(() =>
    typeof window !== "undefined" && window.innerWidth <= 520 ? "two_weeks" : "two_weeks"
  );
  const [anchorDate, setAnchorDate] = useState<Date>(() => new Date());
  const todayKey = useMemo(() => toIsoDateLocal(new Date()), []);
  const [selectedDayKey, setSelectedDayKey] = useState<string>(todayKey);
  const [banner, setBanner] = useState<{ text: string; isError: boolean } | null>(null);
  const [busyAction, setBusyAction] = useState(false);

  // Reschedule modal state
  const [rescheduleTarget, setRescheduleTarget] = useState<PlanSession | null>(null);
  const [rescheduleDate, setRescheduleDate] = useState<string>(todayKey);

  // Edit target modal state
  const [editTarget, setEditTarget] = useState<PlanSession | null>(null);
  const [editTitle, setEditTitle] = useState("");
  const [editType, setEditType] = useState("easy_aerobic");
  const [editDistMin, setEditDistMin] = useState("0");
  const [editDistMax, setEditDistMax] = useState("0");
  const [editDurMin, setEditDurMin] = useState("0");
  const [editDurMax, setEditDurMax] = useState("0");
  const [editHrCap, setEditHrCap] = useState("145");
  const [editNotes, setEditNotes] = useState("");

  useEffect(() => {
    const onResize = () => {
      const folded = window.innerWidth <= 520;
      setIsFoldedPhone(folded);
      if (folded) setViewMode("two_weeks");
    };
    window.addEventListener("resize", onResize);
    return () => window.removeEventListener("resize", onResize);
  }, []);

  const plan = data?.plan ?? null;
  const outcomes = data?.outcomes ?? [];
  const eligibleShoes = data?.eligible_shoes ?? [];
  const todayTarget = data?.today_adapted_target ?? null;
  const isProvisional = plan?.status === "provisional";

  const activitiesByDay = useMemo(() => {
    const map = new Map<string, ActivityRecord[]>();
    for (const act of data?.activities ?? []) {
      const key = act.start_iso.slice(0, 10);
      if (!key) continue;
      const arr = map.get(key) ?? [];
      arr.push(act);
      map.set(key, arr);
    }
    return map;
  }, [data?.activities]);

  const sessionsByDay = useMemo(() => {
    const map = new Map<string, PlanSession[]>();
    for (const s of plan?.sessions ?? []) {
      const arr = map.get(s.date) ?? [];
      arr.push(s);
      map.set(s.date, arr);
    }
    return map;
  }, [plan?.sessions]);

  const loadByDay = useMemo(() => {
    const map = new Map<string, DailyLoadPoint>();
    for (const pt of data?.daily_load ?? []) {
      map.set(pt.date, pt);
    }
    return map;
  }, [data?.daily_load]);

  const displayWeeks = useMemo(
    () => buildDisplayWeeks(anchorDate, isFoldedPhone ? "two_weeks" : viewMode),
    [anchorDate, isFoldedPhone, viewMode]
  );

  const periodTitle = useMemo(() => {
    if (!isFoldedPhone && viewMode === "month") {
      return anchorDate.toLocaleDateString(undefined, { month: "long", year: "numeric" });
    }
    const first = displayWeeks[0]?.[0];
    const lastWeek = displayWeeks[displayWeeks.length - 1];
    const last = lastWeek?.[lastWeek.length - 1];
    if (!first || !last) return "2 Weeks";
    const fmt = (d: Date) => d.toLocaleDateString(undefined, { month: "short", day: "numeric" });
    return `${fmt(first)} – ${fmt(last)}`;
  }, [anchorDate, displayWeeks, isFoldedPhone, viewMode]);

  function shiftPeriod(direction: number) {
    if (!isFoldedPhone && viewMode === "month") {
      setAnchorDate(new Date(anchorDate.getFullYear(), anchorDate.getMonth() + direction, 1));
    } else {
      setAnchorDate(addDaysLocal(anchorDate, direction * 14));
    }
  }

  function openReschedule(session: PlanSession) {
    setRescheduleTarget(session);
    setRescheduleDate(session.date);
  }

  function openEdit(session: PlanSession) {
    setEditTarget(session);
    setEditTitle(session.title ?? resolvedSessionTitle(session));
    setEditType(session.type);
    const dMin = session.target.distance_km[0] ?? 0;
    const dMax = session.target.distance_km[session.target.distance_km.length - 1] ?? dMin;
    const tMin = session.target.duration_min[0] ?? 0;
    const tMax = session.target.duration_min[session.target.duration_min.length - 1] ?? tMin;
    setEditDistMin(String(dMin));
    setEditDistMax(String(dMax));
    setEditDurMin(String(tMin));
    setEditDurMax(String(tMax));
    setEditHrCap(String(session.hr_cap_bpm));
    setEditNotes(session.notes ?? session.purpose ?? "");
  }

  async function handleConfirmReschedule() {
    if (!rescheduleTarget || !rescheduleDate) return;
    setBusyAction(true);
    setBanner(null);
    try {
      const res = await invoke<{ plan: { revision: number } }>("reschedule_plan_session", {
        sessionId: rescheduleTarget.id,
        newDate: rescheduleDate,
        expectedRevision: plan?.revision ?? null,
      });
      setSelectedDayKey(rescheduleDate);
      setRescheduleTarget(null);
      setBanner({
        text: `Moved "${resolvedSessionTitle(rescheduleTarget)}" to ${rescheduleDate} (rev ${res.plan.revision}).`,
        isError: false,
      });
      await onPlanMutated();
    } catch (err) {
      setBanner({
        text: `Reschedule failed: ${err instanceof Error ? err.message : String(err)}`,
        isError: true,
      });
      await onRefresh();
    } finally {
      setBusyAction(false);
    }
  }

  async function handleConfirmEdit() {
    if (!editTarget) return;
    setBusyAction(true);
    setBanner(null);
    const dLo = Math.max(0, Number(editDistMin) || 0);
    const dHi = Math.max(0, Number(editDistMax) || 0);
    const distArr =
      Math.max(dLo, dHi) > 0
        ? Math.abs(dHi - dLo) < 0.05
          ? [Math.max(dLo, dHi)]
          : [Math.min(dLo, dHi), Math.max(dLo, dHi)]
        : [];
    const tLo = Math.max(0, Number(editDurMin) || 0);
    const tHi = Math.max(0, Number(editDurMax) || 0);
    const durArr =
      Math.max(tLo, tHi) > 0
        ? Math.abs(tHi - tLo) < 0.5
          ? [Math.max(tLo, tHi)]
          : [Math.min(tLo, tHi), Math.max(tLo, tHi)]
        : [];
    const hrVal = Math.max(80, Math.min(220, Math.round(Number(editHrCap) || editTarget.hr_cap_bpm)));

    try {
      const res = await invoke<{ plan: { revision: number } }>("update_plan_session", {
        sessionId: editTarget.id,
        title: editTitle.trim(),
        sessionType: editType,
        distanceKm: distArr,
        durationMin: durArr,
        hrCapBpm: hrVal,
        notes: editNotes.trim(),
        expectedRevision: plan?.revision ?? null,
      });
      setEditTarget(null);
      setBanner({
        text: `Updated "${editTitle.trim() || resolvedSessionTitle(editTarget)}" (rev ${res.plan.revision}).`,
        isError: false,
      });
      await onPlanMutated();
    } catch (err) {
      setBanner({
        text: `Edit failed: ${err instanceof Error ? err.message : String(err)}`,
        isError: true,
      });
      await onRefresh();
    } finally {
      setBusyAction(false);
    }
  }

  async function handleExportPlanICS() {
    try {
      const msg = await deliverExportedFile("export_plan_ics", {}, "ics", "iCalendar");
      if (msg !== "cancelled") setBanner({ text: msg, isError: false });
    } catch (err) {
      setBanner({
        text: `ICS export failed: ${err instanceof Error ? err.message : String(err)}`,
        isError: true,
      });
    }
  }

  async function handleExportSessionICS(session: PlanSession) {
    try {
      const msg = await deliverExportedFile(
        "export_session_ics",
        { sessionId: session.id },
        "ics",
        "iCalendar"
      );
      if (msg !== "cancelled") setBanner({ text: msg, isError: false });
    } catch (err) {
      setBanner({
        text: `ICS export failed: ${err instanceof Error ? err.message : String(err)}`,
        isError: true,
      });
    }
  }

  async function handleExportSessionFIT(session: PlanSession) {
    try {
      const msg = await deliverExportedFile(
        "export_session_fit",
        { sessionId: session.id },
        "fit",
        "Garmin Workout FIT"
      );
      if (msg !== "cancelled") {
        setBanner({
          text: `${msg} — Copy to GARMIN/NEWFILES/ over USB.`,
          isError: false,
        });
      }
    } catch (err) {
      setBanner({
        text: `FIT export failed: ${err instanceof Error ? err.message : String(err)}`,
        isError: true,
      });
    }
  }

  const selectedPlanned = sessionsByDay.get(selectedDayKey) ?? [];
  const selectedCompleted = activitiesByDay.get(selectedDayKey) ?? [];
  const selectedDayDate = parseIsoDateLocal(selectedDayKey);
  const selectedDayTitle = selectedDayDate.toLocaleDateString(undefined, {
    weekday: "long",
    month: "short",
    day: "numeric",
  });

  function renderWeekSummaryCard(weekDates: Date[]) {
    const keys = weekDates.map(toIsoDateLocal);
    const weekActs = keys.flatMap((k) => activitiesByDay.get(k) ?? []);
    const weekPlans = keys.flatMap((k) => sessionsByDay.get(k) ?? []);
    const runKm = weekActs
      .filter((a) => classifySportFamily(a.type_key) === "running")
      .reduce((acc, a) => acc + a.distance_m / 1000, 0);
    const allKm = weekActs.reduce((acc, a) => acc + a.distance_m / 1000, 0);
    const doneKm = runKm > 0 ? runKm : allKm;
    const planKm = weekPlans.reduce((acc, s) => acc + (s.target.distance_km[0] ?? 0), 0);
    const weekEndLoad = [...keys].reverse().map((k) => loadByDay.get(k)).find(Boolean);

    return (
      <div className="cal-week-summary">
        <div className="cal-week-km-done">{doneKm.toFixed(1)} km done</div>
        <div className="cal-week-km-plan">{planKm.toFixed(1)} km plan</div>
        <div className="cal-week-counts">
          {weekActs.length} done · {weekPlans.length} plan
        </div>
        {weekEndLoad ? (
          <div className="cal-week-load">
            <span>
              CTL {Math.round(weekEndLoad.ctl)} · ATL {Math.round(weekEndLoad.atl)}
            </span>
            <span
              style={{
                color:
                  weekEndLoad.tsb < -25
                    ? "var(--red)"
                    : weekEndLoad.tsb < -10
                    ? "var(--amber)"
                    : "var(--accent-primary)",
                fontWeight: 600,
              }}
            >
              TSB {weekEndLoad.tsb >= 0 ? "+" : ""}
              {Math.round(weekEndLoad.tsb)}
            </span>
          </div>
        ) : (
          <div className="cal-week-load muted">CTL/ATL/TSB —</div>
        )}
      </div>
    );
  }

  return (
    <div className="cal-shell">
      {/* Header Bar */}
      <div className="card cal-header-card">
        <div className="cal-header-left">
          <div className="cal-nav-group">
            <button
              type="button"
              className="secondary cal-icon-btn"
              onClick={() => shiftPeriod(-1)}
              title="Previous period"
            >
              <ChevronLeft size={16} />
            </button>
            <button
              type="button"
              className="secondary cal-today-btn"
              onClick={() => {
                const now = new Date();
                setAnchorDate(now);
                setSelectedDayKey(toIsoDateLocal(now));
              }}
            >
              Today
            </button>
            <button
              type="button"
              className="secondary cal-icon-btn"
              onClick={() => shiftPeriod(1)}
              title="Next period"
            >
              <ChevronRight size={16} />
            </button>
          </div>

          <h2 className="cal-period-title">{periodTitle}</h2>

          {isProvisional ? (
            <span className="pill amber cal-prov-badge">
              <Sparkles size={12} /> Provisional · Auto-Rolled
            </span>
          ) : plan ? (
            <span className="pill cal-rev-badge">
              rev {plan.revision} · {plan.envelope.mesocycle_phase.replace(/_/g, " ")}
            </span>
          ) : null}
        </div>

        <div className="cal-header-right">
          {!isFoldedPhone && (
            <div className="cal-mode-toggle" role="tablist" aria-label="Calendar view mode">
              <button
                type="button"
                className={`cal-mode-btn ${viewMode === "month" ? "active" : ""}`}
                onClick={() => setViewMode("month")}
              >
                Month
              </button>
              <button
                type="button"
                className={`cal-mode-btn ${viewMode === "two_weeks" ? "active" : ""}`}
                onClick={() => setViewMode("two_weeks")}
              >
                2 Weeks
              </button>
            </div>
          )}

          <button
            type="button"
            className="secondary cal-export-plan-btn"
            disabled={!plan || plan.sessions.length === 0}
            onClick={() => void handleExportPlanICS()}
          >
            <CalendarIcon size={14} />
            <span>Export Plan .ICS</span>
          </button>

          <button
            type="button"
            className="secondary cal-icon-btn"
            disabled={loading}
            onClick={() => void onRefresh()}
            title="Refresh Calendar"
          >
            <RefreshCw size={14} className={loading ? "spin" : undefined} />
          </button>
        </div>
      </div>

      {error && (
        <div className="cal-banner error">
          <ShieldAlert size={15} />
          <span>{error}</span>
        </div>
      )}

      {banner && (
        <div className={`cal-banner ${banner.isError ? "error" : "success"}`}>
          <span>{banner.text}</span>
          <button type="button" className="cal-banner-close" onClick={() => setBanner(null)}>
            <X size={14} />
          </button>
        </div>
      )}

      {/* Main Split: Calendar Grid/Strip + Inline Day Inspector */}
      <div className="cal-workspace">
        <div className="cal-grid-pane">
          {isFoldedPhone ? (
            /* Folded Android Phone (<= 520px): Compact 2-Week Scrollable Strip + Weekly Summary */
            <div className="cal-compact-list">
              {displayWeeks.map((weekDates, wIdx) => (
                <div key={wIdx} className="cal-compact-week">
                  <div className="card cal-compact-week-summary">{renderWeekSummaryCard(weekDates)}</div>
                  {weekDates.map((date) => {
                    const key = toIsoDateLocal(date);
                    const dayPlans = sessionsByDay.get(key) ?? [];
                    const dayActs = activitiesByDay.get(key) ?? [];
                    const isToday = key === todayKey;
                    const isSelected = key === selectedDayKey;
                    return (
                      <div
                        key={key}
                        className={`card cal-compact-day ${isSelected ? "selected" : ""} ${
                          isToday ? "today" : ""
                        }`}
                        onClick={() => setSelectedDayKey(key)}
                      >
                        <div className="cal-compact-day-hdr">
                          <span className="cal-day-num">
                            {date.toLocaleDateString(undefined, {
                              weekday: "short",
                              month: "short",
                              day: "numeric",
                            })}
                          </span>
                          <div style={{ display: "flex", gap: 6, alignItems: "center" }}>
                            {isToday && <span className="pill green">Today</span>}
                            {isProvisional && dayPlans.length > 0 && (
                              <span className="pill amber">Provisional</span>
                            )}
                          </div>
                        </div>

                        {dayActs.map((act) => (
                          <button
                            key={act.garmin_id}
                            type="button"
                            className="cal-completed-pill"
                            style={{ background: sportPillColor(act.type_key) }}
                            onClick={(e) => {
                              e.stopPropagation();
                              setSelectedDayKey(key);
                              onOpenActivity(act.garmin_id);
                            }}
                          >
                            <ActivityIcon size={12} />
                            <span>
                              {act.name || act.type_key} ·{" "}
                              {act.distance_m > 50
                                ? `${(act.distance_m / 1000).toFixed(1)} km`
                                : formatDurationCompact(act.duration_sec)}
                            </span>
                          </button>
                        ))}

                        {dayPlans.map((s) => {
                          const status = resolveSessionStatus(s, dayActs, outcomes, todayTarget, todayKey);
                          const clr = statusColors(status);
                          return (
                            <div
                              key={s.id}
                              className="cal-planned-pill"
                              style={{
                                borderColor: clr.border,
                                background: clr.bg,
                              }}
                            >
                              <div className="cal-planned-top">
                                <span className="cal-planned-title">{resolvedSessionTitle(s)}</span>
                                <span className="cal-planned-status" style={{ color: clr.color }}>
                                  {status}
                                </span>
                              </div>
                              <div className="cal-planned-sub">
                                {s.target.distance_km[0]
                                  ? `${s.target.distance_km[0].toFixed(1)} km`
                                  : s.target.duration_min[0]
                                  ? `${Math.round(s.target.duration_min[0])} min`
                                  : `HR <= ${s.hr_cap_bpm} bpm`}
                              </div>
                            </div>
                          );
                        })}
                      </div>
                    );
                  })}
                </div>
              ))}
            </div>
          ) : (
            /* Desktop & Unfolded Foldable: 8-Column Grid (Mon-Sun + Week Summary) */
            <div className="cal-desktop-grid">
              <div className="cal-weekdays-row">
                {["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"].map((label) => (
                  <div key={label} className="cal-weekday-hdr">
                    {label}
                  </div>
                ))}
                <div className="cal-weekday-hdr">Week Summary</div>
              </div>

              {displayWeeks.map((weekDates, wIdx) => (
                <div key={wIdx} className="cal-week-row">
                  {weekDates.map((date) => {
                    const key = toIsoDateLocal(date);
                    const isCurrentMonth =
                      viewMode === "two_weeks" || date.getMonth() === anchorDate.getMonth();
                    const isToday = key === todayKey;
                    const isSelected = key === selectedDayKey;
                    const dayActs = activitiesByDay.get(key) ?? [];
                    const dayPlans = sessionsByDay.get(key) ?? [];

                    return (
                      <div
                        key={key}
                        className={`cal-day-cell ${isSelected ? "selected" : ""} ${
                          isToday ? "today" : ""
                        } ${isCurrentMonth ? "" : "outside-month"}`}
                        onClick={() => setSelectedDayKey(key)}
                      >
                        <div className="cal-day-cell-hdr">
                          <span className={`cal-day-badge ${isToday ? "today" : ""}`}>
                            {date.getDate()}
                          </span>
                          {isProvisional && dayPlans.length > 0 && (
                            <span className="cal-prov-chip">Prov</span>
                          )}
                        </div>

                        <div className="cal-day-items">
                          {dayActs.slice(0, viewMode === "month" ? 2 : 4).map((act) => (
                            <button
                              key={act.garmin_id}
                              type="button"
                              className="cal-completed-pill"
                              style={{ background: sportPillColor(act.type_key) }}
                              onClick={(e) => {
                                e.stopPropagation();
                                setSelectedDayKey(key);
                                onOpenActivity(act.garmin_id);
                              }}
                              title={act.name || act.type_key}
                            >
                              <ActivityIcon size={11} />
                              <span>
                                {act.distance_m > 50
                                  ? `${(act.distance_m / 1000).toFixed(1)} km`
                                  : formatDurationCompact(act.duration_sec)}
                              </span>
                            </button>
                          ))}

                          {dayPlans.slice(0, viewMode === "month" ? 2 : 4).map((s) => {
                            const status = resolveSessionStatus(s, dayActs, outcomes, todayTarget, todayKey);
                            const clr = statusColors(status);
                            return (
                              <div
                                key={s.id}
                                className="cal-planned-pill"
                                style={{
                                  borderColor: clr.border,
                                  background: clr.bg,
                                }}
                              >
                                <div className="cal-planned-top">
                                  <span className="cal-planned-title">{resolvedSessionTitle(s)}</span>
                                </div>
                                <div className="cal-planned-sub">
                                  <span>
                                    {s.target.distance_km[0]
                                      ? `${s.target.distance_km[0].toFixed(1)} km`
                                      : s.target.duration_min[0]
                                      ? `${Math.round(s.target.duration_min[0])} min`
                                      : `HR <${s.hr_cap_bpm}`}
                                  </span>
                                  <span className="cal-planned-status" style={{ color: clr.color }}>
                                    {status}
                                  </span>
                                </div>
                              </div>
                            );
                          })}
                        </div>
                      </div>
                    );
                  })}

                  <div className="card cal-week-summary-cell">{renderWeekSummaryCard(weekDates)}</div>
                </div>
              ))}
            </div>
          )}
        </div>

        {/* Inline Day Inspector */}
        <aside className="card cal-inspector">
          <div className="cal-inspector-hdr">
            <div>
              <h3 style={{ margin: 0 }}>{selectedDayTitle}</h3>
              <div className="cal-inspector-date">{selectedDayKey}</div>
            </div>
            {isProvisional && selectedPlanned.length > 0 && (
              <span className="pill amber">Provisional</span>
            )}
          </div>

          <div className="cal-inspector-section">
            <div className="cal-inspector-label">Planned Sessions ({selectedPlanned.length})</div>
            {selectedPlanned.length === 0 ? (
              <div className="cal-empty-box">
                No planned session on this date. Select any scheduled day to reschedule, edit targets,
                ask Coach to swap, or export `.ics` / `.fit`.
              </div>
            ) : (
              selectedPlanned.map((session) => {
                const status = resolveSessionStatus(
                  session,
                  selectedCompleted,
                  outcomes,
                  todayTarget,
                  todayKey
                );
                const clr = statusColors(status);
                const shoe = resolveEligibleShoeForSession(session, eligibleShoes);
                const notes = resolvedSessionNotes(session);

                return (
                  <div key={session.id} className="cal-session-card">
                    <div className="cal-session-top">
                      <div>
                        <div className="cal-session-title">{resolvedSessionTitle(session)}</div>
                        <div className="cal-session-typology">
                          {typologyDisplayName(session.type)}
                        </div>
                      </div>
                      <span
                        className="cal-status-badge"
                        style={{
                          color: clr.color,
                          background: clr.bg,
                          borderColor: clr.border,
                        }}
                      >
                        {status}
                      </span>
                    </div>

                    <div className="cal-session-metrics">
                      {session.target.distance_km.length > 0 && (
                        <span>
                          <Ruler size={12} /> Distance: {formatRange(session.target.distance_km, "km", 1)}
                        </span>
                      )}
                      {session.target.duration_min.length > 0 && (
                        <span>
                          <Clock size={12} /> Duration: {formatRange(session.target.duration_min, "min", 0)}
                        </span>
                      )}
                      <span>
                        <Heart size={12} /> HR Ceiling: &lt;= {session.hr_cap_bpm} bpm
                      </span>
                      {shoe && (
                        <span style={{ color: "var(--accent-primary)", fontWeight: 500 }}>
                          Shoe: {shoe}
                        </span>
                      )}
                      {notes && <p className="cal-session-notes">{notes}</p>}
                    </div>

                    <div className="cal-session-actions">
                      <div className="cal-action-row">
                        <button
                          type="button"
                          className="secondary"
                          onClick={() => openReschedule(session)}
                        >
                          <CalendarIcon size={13} /> Reschedule
                        </button>
                        <button
                          type="button"
                          className="secondary"
                          onClick={() => openEdit(session)}
                        >
                          <Edit3 size={13} /> Edit Target
                        </button>
                      </div>

                      <button
                        type="button"
                        className="primary cal-swap-btn"
                        onClick={() => onAskCoachSwap(session)}
                      >
                        <MessageSquare size={13} /> Ask Coach to Swap
                      </button>

                      <div className="cal-action-row">
                        <button
                          type="button"
                          className="secondary"
                          onClick={() => void handleExportSessionICS(session)}
                        >
                          <CalendarIcon size={13} /> Export .ICS
                        </button>
                        <button
                          type="button"
                          className="secondary"
                          onClick={() => void handleExportSessionFIT(session)}
                        >
                          <Download size={13} /> Export .FIT (USB)
                        </button>
                      </div>
                      <div className="cal-fit-note">{FIT_USB_HELPER_NOTE}</div>
                    </div>
                  </div>
                );
              })
            )}
          </div>

          <div className="cal-inspector-section">
            <div className="cal-inspector-label">Completed Activities ({selectedCompleted.length})</div>
            {selectedCompleted.length === 0 ? (
              <div className="cal-empty-box">No synced Garmin activities on {selectedDayKey}.</div>
            ) : (
              selectedCompleted.map((act) => (
                <button
                  key={act.garmin_id}
                  type="button"
                  className="cal-activity-link"
                  onClick={() => onOpenActivity(act.garmin_id)}
                >
                  <div style={{ display: "flex", alignItems: "center", gap: 8, minWidth: 0 }}>
                    <span
                      className="cal-sport-dot"
                      style={{ background: sportPillColor(act.type_key) }}
                    />
                    <div style={{ textAlign: "left", minWidth: 0 }}>
                      <div className="cal-act-title">{act.name || act.type_key}</div>
                      <div className="cal-act-meta">
                        {act.distance_m > 50 ? `${(act.distance_m / 1000).toFixed(2)} km · ` : ""}
                        {formatDurationCompact(act.duration_sec)}
                        {act.average_hr ? ` · ${Math.round(act.average_hr)} bpm` : ""}
                      </div>
                    </div>
                  </div>
                  <ChevronRight size={14} />
                </button>
              ))
            )}
          </div>
        </aside>
      </div>

      {/* Reschedule Modal */}
      {rescheduleTarget && (
        <div className="cal-modal-backdrop" onClick={() => setRescheduleTarget(null)}>
          <div className="card cal-modal" onClick={(e) => e.stopPropagation()}>
            <h3 style={{ marginTop: 0 }}>Reschedule Session</h3>
            <p style={{ color: "var(--muted)", fontSize: 13 }}>
              {resolvedSessionTitle(rescheduleTarget)} (currently {rescheduleTarget.date})
            </p>
            <label className="cal-field">
              <span>Target Date</span>
              <input
                type="date"
                value={rescheduleDate}
                onChange={(e) => setRescheduleDate(e.target.value)}
              />
            </label>
            <div className="cal-modal-actions">
              <button
                type="button"
                className="secondary"
                onClick={() => setRescheduleTarget(null)}
              >
                Cancel
              </button>
              <button
                type="button"
                className="primary"
                disabled={busyAction || !rescheduleDate}
                onClick={() => void handleConfirmReschedule()}
              >
                Move Session
              </button>
            </div>
          </div>
        </div>
      )}

      {/* Edit Target Modal */}
      {editTarget && (
        <div className="cal-modal-backdrop" onClick={() => setEditTarget(null)}>
          <div className="card cal-modal cal-modal-wide" onClick={(e) => e.stopPropagation()}>
            <h3 style={{ marginTop: 0 }}>Edit Session Target</h3>
            <p style={{ color: "var(--muted)", fontSize: 13 }}>Scheduled for {editTarget.date}</p>
            <div className="cal-form-grid">
              <label className="cal-field">
                <span>Title</span>
                <input
                  type="text"
                  value={editTitle}
                  onChange={(e) => setEditTitle(e.target.value)}
                />
              </label>

              <label className="cal-field">
                <span>Typology</span>
                <select value={editType} onChange={(e) => setEditType(e.target.value)}>
                  {RUN_TYPOLOGY_OPTIONS.map((opt) => (
                    <option key={opt.value} value={opt.value}>
                      {opt.label}
                    </option>
                  ))}
                </select>
              </label>

              <div className="cal-field-row">
                <label className="cal-field">
                  <span>Min km</span>
                  <input
                    type="number"
                    step="0.5"
                    min="0"
                    value={editDistMin}
                    onChange={(e) => setEditDistMin(e.target.value)}
                  />
                </label>
                <label className="cal-field">
                  <span>Max km</span>
                  <input
                    type="number"
                    step="0.5"
                    min="0"
                    value={editDistMax}
                    onChange={(e) => setEditDistMax(e.target.value)}
                  />
                </label>
              </div>

              <div className="cal-field-row">
                <label className="cal-field">
                  <span>Min duration (min)</span>
                  <input
                    type="number"
                    step="5"
                    min="0"
                    value={editDurMin}
                    onChange={(e) => setEditDurMin(e.target.value)}
                  />
                </label>
                <label className="cal-field">
                  <span>Max duration (min)</span>
                  <input
                    type="number"
                    step="5"
                    min="0"
                    value={editDurMax}
                    onChange={(e) => setEditDurMax(e.target.value)}
                  />
                </label>
              </div>

              <label className="cal-field">
                <span>HR Cap (bpm)</span>
                <input
                  type="number"
                  min="80"
                  max="220"
                  value={editHrCap}
                  onChange={(e) => setEditHrCap(e.target.value)}
                />
              </label>

              <label className="cal-field">
                <span>Notes (e.g. 4x1000m @ 4:20/km)</span>
                <textarea
                  rows={3}
                  value={editNotes}
                  onChange={(e) => setEditNotes(e.target.value)}
                />
              </label>
            </div>

            <div className="cal-modal-actions">
              <button type="button" className="secondary" onClick={() => setEditTarget(null)}>
                Cancel
              </button>
              <button
                type="button"
                className="primary"
                disabled={busyAction}
                onClick={() => void handleConfirmEdit()}
              >
                Save Target
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
