import { useEffect, useMemo, useRef, useState } from "react";
import { getVersion } from "@tauri-apps/api/app";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { open, save } from "@tauri-apps/plugin-dialog";
import { isPermissionGranted, requestPermission } from "@tauri-apps/plugin-notification";
import type { Update } from "@tauri-apps/plugin-updater";
import {
  Activity,
  AlertTriangle,
  ArrowLeft,
  ArrowUp,
  Bell,
  Calendar,
  Check,
  ChevronDown,
  ChevronRight,
  Clipboard,
  Compass,
  Download,
  Eye,
  EyeOff,
  FileText,
  Footprints,
  HeartPulse,
  Menu,
  MessageSquare,
  Mic,
  Moon,
  MoreHorizontal,
  Paperclip,
  Plus,
  RefreshCw,
  Search,
  Settings,
  Sparkles,
  Square,
  SquarePen,
  Sun,
  Trash2,
  TrendingUp,
  Trophy,
  Upload,
  X,
} from "lucide-react";
import { CalendarView, closeActiveCalendarOverlay } from "./components/CalendarView";
import {
  MAX_VOICE_DURATION_SEC,
  startVoiceRecording,
  type RecordedVoiceClip,
  type VoiceRecorderSession,
} from "./utils/voiceRecorder";
import { CoachMarkdown } from "./components/CoachMarkdown";
import { ErrorBoundary } from "./components/ErrorBoundary";
import { ExpandableChart, closeActiveExpandedChart } from "./components/ExpandableChart";
import { ExplorerView } from "./components/ExplorerView";
import { GearView } from "./components/GearView";
import { HRVView } from "./components/HRVView";
import { OnboardingWizard } from "./components/OnboardingWizard";
import { RecordsView } from "./components/RecordsView";
import { SleepView } from "./components/SleepView";
import { TrendsView } from "./components/TrendsView";
import { UpdatedStamp } from "./components/UpdatedStamp";
import {
  CROSS_TRAINING_IMPACT_LEVELS,
  CROSS_TRAINING_MODALITIES,
  RACE_DISTANCE_PRESETS,
  SESSION_FEEL_OPTIONS,
  classifySportFamily,
  createDefaultCrossTrainingSlot,
  isHyroxDisciplineEnabled,
  isWaterSport,
  parseValidHrBpm,
  presetDistanceKm,
  presetFromDistanceKm,
  sanitizeHrInput,
  type ActivitiesPagePayload,
  type ActivityDetailPayload,
  type ActivityRecord,
  type ActivitySportFilter,
  type AnalyticsDatasetPayload,
  type AthleteConfig,
  type AthleteType,
  type AuthoritativeTarget,
  type BackfillProgressEvent,
  type BodyBatteryPoint,
  type BootstrapState,
  type CachedHealthTakes,
  type CalendarActionOp,
  type CalendarActionProposal,
  type CalendarDataPayload,
  type CalendarOutcomeEntry,
  type ChatMessage,
  type CloudSyncReport,
  type CloudSyncStatus,
  type CoachUpdateProposal,
  type CrossTrainingImpactLevel,
  type CrossTrainingModality,
  type CrossTrainingSlot,
  type DailyBriefingRecord,
  type DayRecord,
  type ExecutionMode,
  type ExplorerSportFilter,
  type ExplorerSummaryPayload,
  type FirstUseStage,
  type FitLap,
  type FitTrackPoint,
  type GearForensicsSnapshot,
  type GoalType,
  type HrZoneSeconds,
  type InlineAudioAttachment,
  type ModelSettings,
  type MorningNotificationConfig,
  type MorningNotificationPayload,
  type PlanFile,
  type PlanSession,
  type PostRunContext,
  type RaceDistancePreset,
  type ReadinessState,
  type RecordsPayload,
  type RecordsProgressEvent,
  type SessionFeel,
  type SportFamily,
  type SwimLength,
  type ThemeMode,
  type ThinkingLevel,
  type TrainingDiscipline,
  type UserProfile,
} from "./types";

type NavTab =
  | "today"
  | "calendar"
  | "activities"
  | "trends"
  | "sleep"
  | "hrv"
  | "records"
  | "explorer"
  | "gear"
  | "coach"
  | "settings";

const SIDEBAR_TABS: NavTab[] = [
  "today",
  "calendar",
  "activities",
  "trends",
  "sleep",
  "hrv",
  "records",
  "explorer",
  "coach",
  "gear",
];

type LayoutTier = "compact" | "medium" | "expanded";

declare global {
  interface Window {
    __splitsHandleBack?: () => "consumed" | "root";
    __splitsOpenToday?: () => void;
    SplitsAndroidNotifications?: {
      postTest: (title: string, body: string) => void;
      setEnabled: (enabled: boolean) => void;
    };
  }
}

const ACTIVITIES_PAGE_SIZE = 50;

const ACTIVITY_SPORT_FILTERS: { id: ActivitySportFilter; label: string }[] = [
  { id: "all", label: "All" },
  { id: "running", label: "Running" },
  { id: "swimming", label: "Swimming" },
  { id: "cycling", label: "Cycling" },
  { id: "other", label: "Other" },
];

const INSIGHTS_TABS: { id: NavTab; label: string }[] = [
  { id: "trends", label: "Trends" },
  { id: "sleep", label: "Sleep" },
  { id: "hrv", label: "HRV" },
  { id: "records", label: "Records" },
];

const INSIGHTS_TAB_SET = new Set<NavTab>(["trends", "sleep", "hrv", "records"]);
const UTILITY_TAB_SET = new Set<NavTab>(["gear", "explorer", "settings"]);

function computeLayoutTier(): LayoutTier {
  if (typeof window === "undefined") return "expanded";
  const w = window.innerWidth;
  if (w < 600) return "compact";
  if (w < 960) return "medium";
  return "expanded";
}

function thinkingShortLabel(level: ThinkingLevel): string {
  switch (level) {
    case "LOW":
      return "Low";
    case "HIGH":
      return "High";
    default:
      return "Med";
  }
}

const GEMINI_MODEL_OPTIONS = [
  { id: "gemini-4-hydrogen", label: "Gemini 4 Hydrogen", short: "Hydrogen" },
  { id: "gemini-3.1-pro-preview", label: "Gemini 3.1 Pro", short: "3.1 Pro" },
  { id: "gemini-2.5-pro", label: "Gemini 2.5 Pro", short: "2.5 Pro" },
  { id: "gemini-2.5-flash", label: "Gemini 2.5 Flash", short: "2.5 Flash" },
];

function shortModelName(id: string): string {
  const known = GEMINI_MODEL_OPTIONS.find((m) => m.id === id)?.short;
  if (known) return known;
  if (id === "gemini-3-flash-preview") return "3 Flash";
  if (id === "gemini-3.1-flash-lite-preview") return "3.1 Flash-Lite";
  return id;
}

function toLocalIsoDate(d: Date): string {
  const y = d.getFullYear();
  const m = String(d.getMonth() + 1).padStart(2, "0");
  const day = String(d.getDate()).padStart(2, "0");
  return `${y}-${m}-${day}`;
}

function formatTodayHeading(date = new Date()): string {
  return date.toLocaleDateString(undefined, {
    weekday: "long",
    month: "long",
    day: "numeric",
  });
}

function formatSleepDuration(sec: number | null | undefined): string {
  if (!sec || !Number.isFinite(sec) || sec <= 0) return "–";
  const mins = Math.round(sec / 60);
  if (mins >= 60) {
    return `${Math.floor(mins / 60)} h ${mins % 60} min`;
  }
  return `${mins} min`;
}

function formatStageCompact(sec: number | null | undefined): string {
  if (!sec || !Number.isFinite(sec) || sec <= 0) return "0m";
  const mins = Math.round(sec / 60);
  if (mins >= 60) {
    return `${Math.floor(mins / 60)}h ${mins % 60}m`;
  }
  return `${mins}m`;
}

function extractHhMm(iso: string | null | undefined): string | null {
  if (!iso) return null;
  const trimmed = iso.trim();
  const tIdx = trimmed.indexOf("T");
  if (tIdx >= 0 && trimmed.length >= tIdx + 6) {
    const hhmm = trimmed.slice(tIdx + 1, tIdx + 6);
    if (/^\d{2}:\d{2}$/.test(hhmm)) return hhmm;
  }
  if (/^\d{4}-\d{2}-\d{2} \d{2}:\d{2}/.test(trimmed)) {
    return trimmed.slice(11, 16);
  }
  return null;
}

function formatHrvStatus(status: string | null | undefined): {
  label: string;
  tone: "green" | "amber" | "red";
} | null {
  if (!status || !status.trim()) return null;
  const upper = status.trim().toUpperCase();
  const label = upper
    .split(/[_\s]+/)
    .map((w) => w.charAt(0) + w.slice(1).toLowerCase())
    .join(" ");
  if (upper === "BALANCED" || upper === "OPTIMAL" || upper === "GOOD") {
    return { label, tone: "green" };
  }
  if (upper === "LOW" || upper === "POOR" || upper === "STRAINED") {
    return { label, tone: "red" };
  }
  return { label, tone: "amber" };
}

function stressDescriptor(level: number | null | undefined): string {
  if (level == null || level < 0) return "No reading";
  if (level <= 25) return "Rest";
  if (level <= 50) return "Low";
  if (level <= 75) return "Medium";
  return "High";
}

function formatPhaseLabel(phase: string | null | undefined): string {
  if (!phase || !phase.trim()) return "base";
  return phase.replace(/_/g, " ");
}

function thinkingLabel(level: ThinkingLevel): string {
  switch (level) {
    case "LOW":
      return "Low";
    case "HIGH":
      return "High";
    default:
      return "Medium";
  }
}

function formatCompactTokenCount(count: number): string {
  if (count >= 1000) {
    return `${(count / 1000).toFixed(1)}k`;
  }
  return String(count);
}

const ISO_WEEKDAY_SHORT: { day: number; label: string }[] = [
  { day: 1, label: "Mon" },
  { day: 2, label: "Tue" },
  { day: 3, label: "Wed" },
  { day: 4, label: "Thu" },
  { day: 5, label: "Fri" },
  { day: 6, label: "Sat" },
  { day: 7, label: "Sun" },
];

function formatPace(secPerKm: number | null | undefined): string {
  if (!secPerKm || !Number.isFinite(secPerKm) || secPerKm <= 0) return "–";
  const total = Math.round(secPerKm);
  return `${Math.floor(total / 60)}:${String(total % 60).padStart(2, "0")}/km`;
}

function formatSwimPace(secPer100m: number | null | undefined): string {
  if (!secPer100m || !Number.isFinite(secPer100m) || secPer100m <= 0) return "–";
  const total = Math.round(secPer100m);
  return `${Math.floor(total / 60)}:${String(total % 60).padStart(2, "0")}/100m`;
}

function formatElapsedAxis(sec: number): string {
  const total = Math.max(0, Math.round(sec));
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = total % 60;
  if (h > 0) {
    return `${h}:${String(m).padStart(2, "0")}`;
  }
  return `${m}:${String(s).padStart(2, "0")}`;
}

function formatDuration(sec: number): string {
  const total = Math.max(0, Math.round(sec));
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = total % 60;
  return h > 0
    ? `${h}:${String(m).padStart(2, "0")}:${String(s).padStart(2, "0")}`
    : `${m}:${String(s).padStart(2, "0")}`;
}

type BriefingVerdictTone = "green" | "amber" | "blue" | "red";

function deriveBriefingVerdictStrip(r: ReadinessState): {
  tone: BriefingVerdictTone;
  pillLabel: string;
  rxText: string;
  primaryFlag: string | null;
} {
  const decision = r.prescription_summary.decision.trim().toUpperCase();
  const hardBlocks = r.gatekeeper.hard_blocks;
  const cautionFlags = r.gatekeeper.caution_flags;

  let tone: BriefingVerdictTone;
  let pillLabel: string;
  if (decision === "CROSS_TRAIN") {
    tone = "blue";
    pillLabel = "🔵 BLUE · CROSS-TRAIN";
  } else if (
    decision === "REST_DECOMPRESSION" ||
    !r.gatekeeper.run_permitted ||
    hardBlocks.length > 0
  ) {
    tone = "red";
    pillLabel = "🔴 RED · REST";
  } else if (decision === "ADAPTED_RUN" || cautionFlags.length > 0) {
    tone = "amber";
    pillLabel = "🟡 AMBER · ADAPTED / CAUTION";
  } else {
    tone = "green";
    pillLabel = "🟢 GREEN · RUN";
  }

  const hrCap = r.prescription_summary.hr_ceiling_bpm;
  const distKm = r.prescription_summary.distance_km;
  const durMin = r.prescription_summary.duration_mins;
  let rxText = "";
  if (tone === "red") {
    rxText = hrCap > 0 ? `Walk HR ≤ ${hrCap} bpm · Rest` : "Rest & decompression";
  } else if (tone === "blue") {
    const parts: string[] = [];
    if (hrCap > 0) parts.push(`HR ≤ ${hrCap} bpm`);
    if (durMin > 0) parts.push(`${durMin} min`);
    rxText = parts.length > 0 ? parts.join(" · ") : "Low-impact cross-train";
  } else {
    const parts: string[] = [];
    if (hrCap > 0) parts.push(`HR ≤ ${hrCap} bpm`);
    if (distKm > 0) parts.push(`${distKm.toFixed(1)} km`);
    rxText = parts.join(" · ");
  }

  const rawFlag = hardBlocks[0] ?? cautionFlags[0] ?? null;
  const primaryFlag = rawFlag && rawFlag.trim().length > 0 ? rawFlag.trim() : null;

  return { tone, pillLabel, rxText, primaryFlag };
}

export default function App() {
  const [state, setState] = useState<BootstrapState | null>(null);
  const [tab, setTab] = useState<NavTab>("today");
  const [garminKeyInput, setGarminKeyInput] = useState("");
  const [geminiKeyInput, setGeminiKeyInput] = useState("");
  const [onboardStep, setOnboardStep] = useState<1 | 2 | 3>(1);
  const [busy, setBusy] = useState(false);
  const [statusMsg, setStatusMsg] = useState<string | null>(null);
  const [coachError, setCoachError] = useState<string | null>(null);
  const [syncProgressMsg, setSyncProgressMsg] = useState<string | null>(null);

  const [chatInput, setChatInput] = useState("");
  const [messages, setMessages] = useState<ChatMessage[]>([]);
  const [lastTurnPromptTokens, setLastTurnPromptTokens] = useState(0);
  const [lastTurnCachedTokens, setLastTurnCachedTokens] = useState(0);
  const [threadPromptTokens, setThreadPromptTokens] = useState(0);
  const [newXtModality, setNewXtModality] = useState<CrossTrainingModality>("cycling_indoor");
  const [liveToolLabel, setLiveToolLabel] = useState<string | null>(null);
  const [copiedPacket, setCopiedPacket] = useState(false);
  const [showModelPopover, setShowModelPopover] = useState(false);
  const [voiceRecording, setVoiceRecording] = useState(false);
  const [voiceElapsedSec, setVoiceElapsedSec] = useState(0);
  const [voiceProcessing, setVoiceProcessing] = useState(false);
  const voiceSessionRef = useRef<VoiceRecorderSession | null>(null);
  const pendingVoiceCheckInRef = useRef(false);

  const [selectedActivity, setSelectedActivity] = useState<ActivityDetailPayload | null>(null);
  const [detailReturnTab, setDetailReturnTab] = useState<NavTab>("activities");
  const [loadingDetail, setLoadingDetail] = useState(false);
  const [reloadingFit, setReloadingFit] = useState(false);
  const [analyticsData, setAnalyticsData] = useState<AnalyticsDatasetPayload | null>(null);
  const [analyticsLoading, setAnalyticsLoading] = useState(false);
  const [recordsData, setRecordsData] = useState<RecordsPayload | null>(null);
  const [recordsLoading, setRecordsLoading] = useState(false);
  const [recordsError, setRecordsError] = useState<string | null>(null);
  const [recordsProgress, setRecordsProgress] = useState<RecordsProgressEvent | null>(null);
  const [recordsStatusMsg, setRecordsStatusMsg] = useState<string | null>(null);
  const [recordsWarning, setRecordsWarning] = useState<string | null>(null);
  const [explorerFilter, setExplorerFilter] = useState<ExplorerSportFilter>("run");
  const [explorerData, setExplorerData] = useState<ExplorerSummaryPayload | null>(null);
  const [explorerLoading, setExplorerLoading] = useState(false);
  const [explorerError, setExplorerError] = useState<string | null>(null);
  const [gearData, setGearData] = useState<GearForensicsSnapshot | null>(null);
  const [gearLoading, setGearLoading] = useState(false);
  const [gearError, setGearError] = useState<string | null>(null);
  const [calendarData, setCalendarData] = useState<CalendarDataPayload | null>(null);
  const [calendarLoading, setCalendarLoading] = useState(false);
  const [calendarError, setCalendarError] = useState<string | null>(null);
  const [backfillBusy, setBackfillBusy] = useState(false);
  const [syncWatchBusy, setSyncWatchBusy] = useState(false);
  const [backfillProgress, setBackfillProgress] = useState<BackfillProgressEvent | null>(null);
  const [backfillStatus, setBackfillStatus] = useState<string | null>(null);
  const [syncEpoch, setSyncEpoch] = useState(0);
  const autoBackfillTriggeredRef = useRef(false);
  const recordsReqIdRef = useRef(0);
  const analyticsReqIdRef = useRef(0);
  const [sleepTake, setSleepTake] = useState<DailyBriefingRecord | null>(null);
  const [hrvTake, setHrvTake] = useState<DailyBriefingRecord | null>(null);

  const [draftConfig, setDraftConfig] = useState<AthleteConfig | null>(null);
  const [draftProfile, setDraftProfile] = useState<UserProfile | null>(null);
  const [distancePreset, setDistancePreset] = useState<RaceDistancePreset>("none");
  const [raceDistanceInput, setRaceDistanceInput] = useState("");
  const [expandedDiffIds, setExpandedDiffIds] = useState<Record<string, boolean>>({});
  const [showOnboarding, setShowOnboarding] = useState(false);
  const [onboardingKey, setOnboardingKey] = useState(0);
  const [showToolsMenu, setShowToolsMenu] = useState(false);
  const [showUtilityMenu, setShowUtilityMenu] = useState(false);
  const gearFetchEpochRef = useRef<number | null>(null);
  const [justCompletedGuidedSetup, setJustCompletedGuidedSetup] = useState(false);
  const [ledgerNotice, setLedgerNotice] = useState<string | null>(null);
  const [paceFloorInput, setPaceFloorInput] = useState("");
  const [vt1PaceInput, setVt1PaceInput] = useState("");
  const [vt2PaceInput, setVt2PaceInput] = useState("");
  const [fresh1kmInput, setFresh1kmInput] = useState("");
  const [compromised1kmInput, setCompromised1kmInput] = useState("");
  const [hyroxTargetTimeInput, setHyroxTargetTimeInput] = useState("");
  const chatInputRef = useRef<HTMLInputElement | null>(null);
  const [showSettingsGarminKey, setShowSettingsGarminKey] = useState(false);
  const [garminVerifyBusy, setGarminVerifyBusy] = useState(false);
  const [garminVerifyStatus, setGarminVerifyStatus] = useState<{ ok: boolean; text: string } | null>(null);
  const [showSettingsGeminiKey, setShowSettingsGeminiKey] = useState(false);
  const [geminiVerifyBusy, setGeminiVerifyBusy] = useState(false);
  const [geminiVerifyStatus, setGeminiVerifyStatus] = useState<{ ok: boolean; text: string } | null>(null);
  const [intervalsKeyInput, setIntervalsKeyInput] = useState("");
  const [showSettingsIntervalsKey, setShowSettingsIntervalsKey] = useState(false);
  const [intervalsTestBusy, setIntervalsTestBusy] = useState(false);
  const [intervalsStatus, setIntervalsStatus] = useState<{ ok: boolean; text: string } | null>(null);
  const [confirmCleanSlate, setConfirmCleanSlate] = useState(false);
  const [cleanSlateBusy, setCleanSlateBusy] = useState(false);

  const [appVersion, setAppVersion] = useState<string>("0.3.1-beta");
  const [bootstrapError, setBootstrapError] = useState<string | null>(null);
  const [themeMode, setThemeMode] = useState<ThemeMode>(() => {
    try {
      const saved = localStorage.getItem("splits_theme_mode");
      return saved === "dark" || saved === "light" ? saved : "system";
    } catch {
      return "system";
    }
  });
  const [briefing, setBriefing] = useState<DailyBriefingRecord | null>(null);
  const [briefingBusy, setBriefingBusy] = useState(false);
  const [briefingError, setBriefingError] = useState<string | null>(null);
  const briefingAttemptedRef = useRef<string | null>(null);
  const briefingReqIdRef = useRef(0);
  const isMountedRef = useRef(true);
  const bbRefreshAttemptedRef = useRef<string | null>(null);
  const [envelopeModalOpen, setEnvelopeModalOpen] = useState(false);
  const [envelopeBusy, setEnvelopeBusy] = useState(false);
  const [envelopeError, setEnvelopeError] = useState<string | null>(null);
  const [envPhase, setEnvPhase] = useState("aerobic_reentry");
  const [envMaxWeeklyKm, setEnvMaxWeeklyKm] = useState("18.0");
  const [envMaxSingleKm, setEnvMaxSingleKm] = useState("6.0");
  const [envMinHours, setEnvMinHours] = useState("48");
  const [envWalkHrCap, setEnvWalkHrCap] = useState("110");
  const [envSessionHrCap, setEnvSessionHrCap] = useState("142");
  const [availableUpdate, setAvailableUpdate] = useState<Update | null>(null);
  const [updateStatus, setUpdateStatus] = useState<string | null>(null);
  const [updateChecking, setUpdateChecking] = useState(false);
  const [updateInstalling, setUpdateInstalling] = useState(false);
  const [updateReadyToRestart, setUpdateReadyToRestart] = useState(false);
  const [updateProgress, setUpdateProgress] = useState<{ downloaded: number; total: number | null } | null>(null);
  const isMobilePlatform =
    typeof navigator !== "undefined" && /Android|iPhone|iPad|iPod/i.test(navigator.userAgent);
  const [layoutTier, setLayoutTier] = useState<LayoutTier>(computeLayoutTier);
  const [lastInsightsTab, setLastInsightsTab] = useState<NavTab>("trends");
  const activeInsightsPillRef = useRef<HTMLButtonElement | null>(null);
  const navHistoryRef = useRef<NavTab[]>([]);
  const prevTabRef = useRef<NavTab>("today");
  const skipHistoryPushRef = useRef(false);
  const handleBackRef = useRef<() => "consumed" | "root">(() => "root");
  const [activitiesList, setActivitiesList] = useState<ActivityRecord[]>([]);
  const [activitiesTotalCount, setActivitiesTotalCount] = useState<number>(0);
  const [activitiesHasMore, setActivitiesHasMore] = useState<boolean>(false);
  const [activitiesLoading, setActivitiesLoading] = useState<boolean>(false);
  const [activitiesLoadingMore, setActivitiesLoadingMore] = useState<boolean>(false);
  const [activitiesSearch, setActivitiesSearch] = useState<string>("");
  const [debouncedActivitiesSearch, setDebouncedActivitiesSearch] = useState<string>("");
  const [activitiesSportFilter, setActivitiesSportFilter] = useState<ActivitySportFilter>("all");
  const activitiesReqIdRef = useRef(0);
  const activitiesSentinelRef = useRef<HTMLDivElement | null>(null);
  const activeCoachTurnRef = useRef(0);
  const coachBusyTurnRef = useRef<number | null>(null);
  const ANDROID_DEBUG_GOOGLE_CLIENT_ID =
    "973226741772-je4f4t8eq7ietfc2m8dtq1e8spj76nub.apps.googleusercontent.com";
  const ANDROID_RELEASE_GOOGLE_CLIENT_ID =
    "973226741772-5he1o4j3fbmanaqe2p1bkfl9qhcrocl0.apps.googleusercontent.com";
  const ANDROID_BUILD_DEFAULT_GOOGLE_CLIENT_ID =
    import.meta.env.DEV || import.meta.env.TAURI_ENV_DEBUG === "true"
      ? ANDROID_DEBUG_GOOGLE_CLIENT_ID
      : ANDROID_RELEASE_GOOGLE_CLIENT_ID;
  const [cloudSyncStatus, setCloudSyncStatus] = useState<CloudSyncStatus | null>(null);
  const [googleClientIdInput, setGoogleClientIdInput] = useState(() =>
    isMobilePlatform ? ANDROID_BUILD_DEFAULT_GOOGLE_CLIENT_ID : ""
  );
  const [googleClientSecretInput, setGoogleClientSecretInput] = useState("");
  const [cloudSyncBusy, setCloudSyncBusy] = useState(false);
  const [cloudSyncActionMsg, setCloudSyncActionMsg] = useState<string | null>(null);
  const [cloudSyncError, setCloudSyncError] = useState<string | null>(null);
  const [dismissedMissingKeysBanner, setDismissedMissingKeysBanner] = useState(false);
  const startupCloudSyncTriggeredRef = useRef(false);
  const [morningNotifConfig, setMorningNotifConfig] = useState<MorningNotificationConfig>({
    enabled: true,
    time_hhmm: "08:00",
    last_sent_date: null,
  });
  const [morningNotifPermGranted, setMorningNotifPermGranted] = useState<boolean | null>(null);
  const [morningNotifBusy, setMorningNotifBusy] = useState(false);
  const [morningNotifStatus, setMorningNotifStatus] = useState<string | null>(null);
  const [morningNotifError, setMorningNotifError] = useState<string | null>(null);
  const reloadRef = useRef<() => Promise<BootstrapState | null>>(async () => null);

  function applyThemeMode(mode: ThemeMode) {
    setThemeMode(mode);
    try {
      localStorage.setItem("splits_theme_mode", mode);
    } catch {
      // ignore storage restrictions
    }
    if (mode === "dark" || mode === "light") {
      document.documentElement.dataset.theme = mode;
    } else {
      delete document.documentElement.dataset.theme;
    }
  }

  async function reload(): Promise<BootstrapState | null> {
    try {
      setBootstrapError(null);
      const data = await invoke<BootstrapState>("get_bootstrap_state");
      setState(data);
      setBriefing(data.daily_briefing ?? null);
      const resolvedTheme: ThemeMode =
        data.theme_mode === "dark" || data.theme_mode === "light" ? data.theme_mode : "system";
      applyThemeMode(resolvedTheme);
      setDraftConfig(data.athlete_config);
      const loadedProfile: UserProfile = data.user_profile ?? {
        athlete_type: "runner",
        onboarding_completed: false,
        runner_config: {
          primary_distance: null,
          hr_first_governor: true,
          pace_floor_sec_per_km: null,
          z2_range_bpm: null,
          z3_range_bpm: null,
          lthr_bpm: null,
          vt1_bpm: null,
          vt2_bpm: null,
          vt1_pace_sec_per_km: null,
          vt2_pace_sec_per_km: null,
          max_hr_bpm: null,
          resting_hr_bpm: null,
        },
        hyrox_config: {
          division: null,
          watch_logging_mode: null,
          target_total_time_sec: null,
          fresh_1km_pace_sec: null,
          compromised_1km_target_sec: null,
          weak_stations: [],
        },
      };
      setDraftProfile(loadedProfile);
      const sec = data.athlete_config.medical.minPaceSecPerKm;
      setPaceFloorInput(
        sec && sec > 0 ? `${Math.floor(sec / 60)}:${String(sec % 60).padStart(2, "0")}` : ""
      );
      setVt1PaceInput(formatMmSsOptional(loadedProfile.runner_config.vt1_pace_sec_per_km));
      setVt2PaceInput(formatMmSsOptional(loadedProfile.runner_config.vt2_pace_sec_per_km));
      setFresh1kmInput(formatMmSsOptional(loadedProfile.hyrox_config.fresh_1km_pace_sec));
      setCompromised1kmInput(formatMmSsOptional(loadedProfile.hyrox_config.compromised_1km_target_sec));
      setHyroxTargetTimeInput(
        loadedProfile.hyrox_config.target_total_time_sec && loadedProfile.hyrox_config.target_total_time_sec > 0
          ? formatDuration(loadedProfile.hyrox_config.target_total_time_sec)
          : ""
      );
      setDistancePreset(
        presetFromDistanceKm(
          data.athlete_config.objective.raceDistanceKm,
          data.athlete_config.objective.goalType !== "race"
        )
      );
      setRaceDistanceInput(
        data.athlete_config.objective.raceDistanceKm && data.athlete_config.objective.raceDistanceKm > 0
          ? data.athlete_config.objective.raceDistanceKm.toFixed(1)
          : ""
      );
      try {
        const csStatus = await invoke<CloudSyncStatus>("get_cloud_sync_status");
        setCloudSyncStatus(csStatus);
        if (csStatus.client_id) {
          setGoogleClientIdInput((prev) => {
            const trimmed = prev.trim();
            if (
              !trimmed ||
              trimmed === ANDROID_DEBUG_GOOGLE_CLIENT_ID ||
              trimmed === ANDROID_RELEASE_GOOGLE_CLIENT_ID
            ) {
              return csStatus.client_id ?? "";
            }
            return prev;
          });
        } else if (isMobilePlatform) {
          setGoogleClientIdInput((prev) =>
            prev.trim() ? prev : ANDROID_BUILD_DEFAULT_GOOGLE_CLIENT_ID
          );
        }
      } catch {
        // Cloud sync status should not block app bootstrap
      }
      try {
        const notifCfg = await invoke<MorningNotificationConfig>("get_morning_notification_config");
        setMorningNotifConfig(notifCfg);
        window.SplitsAndroidNotifications?.setEnabled(notifCfg.enabled);
      } catch {
        // Notification config should not block app bootstrap
      }
      try {
        const granted = await isPermissionGranted();
        setMorningNotifPermGranted(granted);
      } catch {
        // Non-fatal if notification permission check is unsupported
      }
      return data;
    } catch (err) {
      setBootstrapError(err instanceof Error ? err.message : String(err));
      return null;
    }
  }

  async function runUpdateCheck(silent: boolean) {
    if (isMobilePlatform) return;
    if (!silent) {
      setUpdateChecking(true);
      setUpdateStatus("Checking…");
    }
    try {
      const { check } = await import("@tauri-apps/plugin-updater");
      const update = await check();
      if (update) {
        setAvailableUpdate(update);
        setUpdateStatus(`v${update.version} available`);
      } else if (!silent) {
        setAvailableUpdate(null);
        setUpdateStatus("Up to date");
      }
    } catch (err) {
      if (!silent) {
        setUpdateStatus(`Update check failed: ${err instanceof Error ? err.message : String(err)}`);
      }
    } finally {
      if (!silent) {
        setUpdateChecking(false);
      }
    }
  }

  async function handleRelaunchApp() {
    if (isMobilePlatform) return;
    try {
      const { relaunch } = await import("@tauri-apps/plugin-process");
      await relaunch();
    } catch (err) {
      setUpdateStatus(`Restart failed: ${err instanceof Error ? err.message : String(err)}`);
    }
  }

  async function handleInstallUpdate() {
    if (!availableUpdate) return;
    setUpdateInstalling(true);
    setUpdateProgress({ downloaded: 0, total: null });
    setUpdateStatus(`Downloading v${availableUpdate.version}…`);
    let downloaded = 0;
    let total: number | null = null;
    try {
      await availableUpdate.downloadAndInstall((event) => {
        if (event.event === "Started") {
          total = event.data.contentLength ?? null;
          setUpdateProgress({ downloaded: 0, total });
        } else if (event.event === "Progress") {
          downloaded += event.data.chunkLength;
          setUpdateProgress({ downloaded, total });
        } else if (event.event === "Finished") {
          setUpdateProgress({ downloaded: total ?? downloaded, total });
        }
      });
      setUpdateReadyToRestart(true);
      setUpdateStatus(`v${availableUpdate.version} installed. Restart to apply.`);
    } catch (err) {
      setUpdateStatus(`Install failed: ${err instanceof Error ? err.message : String(err)}`);
    } finally {
      setUpdateInstalling(false);
    }
  }

  useEffect(() => {
    void reload();
    void getVersion().then(setAppVersion).catch(() => {});
    if (!isMobilePlatform) {
      void runUpdateCheck(true);
    }
  }, []);

  useEffect(() => {
    if (typeof window === "undefined") return;
    const updateTier = () => setLayoutTier(computeLayoutTier());
    updateTier();
    const compactMq = window.matchMedia("(max-width: 599px)");
    const mediumMq = window.matchMedia("(min-width: 600px) and (max-width: 959px)");
    compactMq.addEventListener("change", updateTier);
    mediumMq.addEventListener("change", updateTier);
    window.addEventListener("resize", updateTier);
    return () => {
      compactMq.removeEventListener("change", updateTier);
      mediumMq.removeEventListener("change", updateTier);
      window.removeEventListener("resize", updateTier);
    };
  }, []);

  useEffect(() => {
    if (!showUtilityMenu) return;
    if (layoutTier !== "compact") {
      setShowUtilityMenu(false);
      return;
    }
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        setShowUtilityMenu(false);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [showUtilityMenu, layoutTier]);

  useEffect(() => {
    if (INSIGHTS_TAB_SET.has(tab)) {
      setLastInsightsTab(tab);
      if (layoutTier === "compact") {
        requestAnimationFrame(() => {
          activeInsightsPillRef.current?.scrollIntoView({
            behavior: "smooth",
            inline: "center",
            block: "nearest",
          });
        });
      }
    }
  }, [tab, layoutTier]);

  useEffect(() => {
    const prev = prevTabRef.current;
    if (prev !== tab) {
      if (skipHistoryPushRef.current) {
        skipHistoryPushRef.current = false;
      } else {
        const stack = navHistoryRef.current;
        if (stack[stack.length - 1] !== prev) {
          stack.push(prev);
          if (stack.length > 25) stack.shift();
        }
      }
      prevTabRef.current = tab;
    }
  }, [tab]);

  reloadRef.current = reload;

  useEffect(() => {
    window.__splitsHandleBack = () => handleBackRef.current();
    window.__splitsOpenToday = () => {
      setSelectedActivity(null);
      setShowUtilityMenu(false);
      setTab("today");
      void reloadRef.current();
    };
    return () => {
      if (window.__splitsHandleBack) {
        delete window.__splitsHandleBack;
      }
      if (window.__splitsOpenToday) {
        delete window.__splitsOpenToday;
      }
      voiceSessionRef.current?.cancel();
      voiceSessionRef.current = null;
    };
  }, []);

  useEffect(() => {
    if (tab === "coach" && pendingVoiceCheckInRef.current) {
      pendingVoiceCheckInRef.current = false;
      void startVoiceCheckIn();
    }
  }, [tab]);

  useEffect(() => {
    const timer = window.setTimeout(() => {
      setDebouncedActivitiesSearch(activitiesSearch.trim());
    }, 200);
    return () => window.clearTimeout(timer);
  }, [activitiesSearch]);

  async function loadActivitiesPage(offset: number, append: boolean) {
    const reqId = ++activitiesReqIdRef.current;
    if (append) {
      setActivitiesLoadingMore(true);
    } else {
      setActivitiesLoading(true);
    }
    try {
      const page = await invoke<ActivitiesPagePayload>("list_activities_page", {
        limit: ACTIVITIES_PAGE_SIZE,
        offset,
        search: debouncedActivitiesSearch || null,
        sport: activitiesSportFilter === "all" ? null : activitiesSportFilter,
      });
      if (activitiesReqIdRef.current !== reqId) return;
      setActivitiesList((prev) => {
        if (!append) return page.activities;
        const seen = new Set(prev.map((a) => a.garmin_id));
        const next = [...prev];
        for (const item of page.activities) {
          if (!seen.has(item.garmin_id)) {
            seen.add(item.garmin_id);
            next.push(item);
          }
        }
        return next;
      });
      setActivitiesTotalCount(page.total_count);
      setActivitiesHasMore(page.has_more);
    } catch {
      // Non-fatal fallback; keep existing rows
    } finally {
      if (activitiesReqIdRef.current === reqId) {
        setActivitiesLoading(false);
        setActivitiesLoadingMore(false);
      }
    }
  }

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (!(e.ctrlKey || e.metaKey)) return;
      if (e.key === ",") {
        e.preventDefault();
        setTab("settings");
        return;
      }
      if (e.key === "0" && SIDEBAR_TABS.length >= 10) {
        e.preventDefault();
        setTab(SIDEBAR_TABS[9]);
        return;
      }
      const num = Number(e.key);
      if (Number.isInteger(num) && num >= 1 && num <= Math.min(9, SIDEBAR_TABS.length)) {
        e.preventDefault();
        const nextTab = SIDEBAR_TABS[num - 1];
        if (nextTab === "activities") {
          setSelectedActivity(null);
        }
        setTab(nextTab);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, []);

  const isOnboarded = Boolean(
    state &&
      (state.settings.profile_onboarded || state.user_profile?.onboarding_completed !== false) &&
      !showOnboarding
  );

  useEffect(() => {
    let active = true;
    void (async () => {
      try {
        const rows = await invoke<ChatMessage[]>("get_chat_history");
        if (active && Array.isArray(rows) && rows.length > 0) {
          setMessages(rows);
          return;
        }
      } catch {
        // Ignore unavailable chat history backend
      }
    })();
    return () => {
      active = false;
    };
  }, []);

  function persistChatHistory(nextMessages: ChatMessage[]) {
    void invoke("save_chat_history", { messages: nextMessages }).catch(() => {
      // Best-effort SQLite persistence
    });
  }

  function clearChatHistoryAll() {
    setMessages([]);
    setLastTurnPromptTokens(0);
    setLastTurnCachedTokens(0);
    setThreadPromptTokens(0);
    void invoke("clear_chat_history").catch(() => {
      // Ignore backend errors
    });
  }

  useEffect(() => {
    if (!isOnboarded || tab !== "activities" || selectedActivity) return;
    void loadActivitiesPage(0, false);
  }, [isOnboarded, tab, selectedActivity, debouncedActivitiesSearch, activitiesSportFilter, syncEpoch]);

  useEffect(() => {
    if (!isOnboarded || tab !== "activities" || selectedActivity) return;
    const node = activitiesSentinelRef.current;
    if (!node || !activitiesHasMore || activitiesLoading || activitiesLoadingMore) return;
    const observer = new IntersectionObserver(
      (entries) => {
        if (entries.some((entry) => entry.isIntersecting)) {
          void loadActivitiesPage(activitiesList.length, true);
        }
      },
      { rootMargin: "240px" }
    );
    observer.observe(node);
    return () => observer.disconnect();
  }, [isOnboarded, tab, selectedActivity, activitiesHasMore, activitiesLoading, activitiesLoadingMore, activitiesList.length]);

  useEffect(() => {
    if (!isOnboarded) return;
    if ((tab === "trends" || tab === "sleep" || tab === "hrv") && !analyticsData) {
      const reqId = ++analyticsReqIdRef.current;
      setAnalyticsLoading(true);
      void (async () => {
        try {
          const res = await invoke<AnalyticsDatasetPayload>("get_analytics_dataset");
          if (analyticsReqIdRef.current === reqId) {
            setAnalyticsData(res);
          }
        } catch {
          // Falls back to bootstrap activities/days if lazy fetch fails
        } finally {
          if (analyticsReqIdRef.current === reqId) {
            setAnalyticsLoading(false);
          }
        }
      })();
    }
  }, [isOnboarded, tab, analyticsData, syncEpoch]);

  useEffect(() => {
    if (!isOnboarded) return;
    if (tab !== "sleep" && tab !== "hrv") return;
    if (sleepTake && hrvTake) return;
    let cancelled = false;
    void invoke<CachedHealthTakes>("get_cached_health_takes")
      .then((res) => {
        if (cancelled) return;
        if (res.sleep_take) setSleepTake(res.sleep_take);
        if (res.hrv_take) setHrvTake(res.hrv_take);
      })
      .catch(() => {});
    return () => {
      cancelled = true;
    };
  }, [isOnboarded, tab, sleepTake, hrvTake]);

  useEffect(() => {
    if (!isOnboarded || tab !== "records") return;
    if (recordsData) return;
    const reqId = ++recordsReqIdRef.current;
    setRecordsLoading(true);
    setRecordsError(null);
    setRecordsProgress(null);
    void (async () => {
      try {
        const res = await invoke<RecordsPayload>("get_records_summary");
        if (recordsReqIdRef.current === reqId) {
          setRecordsData(res);
          void invoke<GearForensicsSnapshot>("get_gear_forensics", { includeRetired: true })
            .then((gear) => setGearData(gear))
            .catch(() => {});
        }
      } catch (err) {
        if (recordsReqIdRef.current === reqId) {
          setRecordsError(err instanceof Error ? err.message : String(err));
        }
      } finally {
        if (recordsReqIdRef.current === reqId) {
          setRecordsLoading(false);
          setRecordsProgress(null);
        }
      }
    })();
  }, [isOnboarded, tab, recordsData, syncEpoch]);

  useEffect(() => {
    if (!isOnboarded || tab !== "explorer") return;
    let cancelled = false;
    setExplorerLoading(true);
    setExplorerError(null);
    void invoke<ExplorerSummaryPayload>("get_explorer_summary", {
      sportFilter: explorerFilter,
    })
      .then((res) => {
        if (!cancelled) setExplorerData(res);
      })
      .catch((err) => {
        if (!cancelled) setExplorerError(err instanceof Error ? err.message : String(err));
      })
      .finally(() => {
        if (!cancelled) setExplorerLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [isOnboarded, tab, explorerFilter, syncEpoch]);

  async function refreshCalendarData() {
    setCalendarLoading(true);
    setCalendarError(null);
    try {
      const res = await invoke<CalendarDataPayload>("get_calendar_data");
      setCalendarData(res);
    } catch (err) {
      setCalendarError(err instanceof Error ? err.message : String(err));
    } finally {
      setCalendarLoading(false);
    }
  }

  useEffect(() => {
    if (!isOnboarded || tab !== "calendar") return;
    let cancelled = false;
    setCalendarLoading(true);
    setCalendarError(null);
    void invoke<CalendarDataPayload>("get_calendar_data")
      .then((res) => {
        if (!cancelled) setCalendarData(res);
      })
      .catch((err) => {
        if (!cancelled) setCalendarError(err instanceof Error ? err.message : String(err));
      })
      .finally(() => {
        if (!cancelled) setCalendarLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [isOnboarded, tab, syncEpoch]);

  useEffect(() => {
    if (!isOnboarded) return;
    const isGearTab = tab === "gear";
    const needsBadgeFetch = gearFetchEpochRef.current !== syncEpoch;
    if (!isGearTab && !needsBadgeFetch) return;
    let cancelled = false;
    if (isGearTab) {
      setGearLoading(true);
      setGearError(null);
    }
    void invoke<GearForensicsSnapshot>("get_gear_forensics", { includeRetired: true })
      .then((res) => {
        if (!cancelled) {
          gearFetchEpochRef.current = syncEpoch;
          setGearData(res);
        }
      })
      .catch((err) => {
        if (!cancelled) {
          gearFetchEpochRef.current = syncEpoch;
          if (isGearTab) {
            setGearError(err instanceof Error ? err.message : String(err));
          }
        }
      })
      .finally(() => {
        if (!cancelled && isGearTab) setGearLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [isOnboarded, tab, syncEpoch]);

  async function handleFullHistoryBackfill() {
    if (backfillBusy) return;
    setBackfillBusy(true);
    setBackfillProgress({
      phase: "fetching",
      page: 1,
      fetched: 0,
      message: "Syncing full Garmin history & GPS coordinates…",
    });
    setBackfillStatus("Syncing full Garmin history & GPS coordinates…");
    try {
      const res = await invoke<{
        synced_activities?: number;
        total_activities?: number;
      }>("backfill_lifetime_history");
      setAnalyticsData(null);
      setRecordsData(null);
      setExplorerData(null);
      setGearData(null);
      setSyncEpoch((e) => e + 1);
      await reload();
      const total = res?.total_activities ?? res?.synced_activities ?? 0;
      setBackfillStatus(`Full history backfill complete (${total.toLocaleString()} workouts indexed).`);
    } catch (err) {
      setBackfillStatus(`Backfill failed: ${err instanceof Error ? err.message : String(err)}`);
    } finally {
      setBackfillBusy(false);
      setTimeout(() => setBackfillProgress(null), 1200);
    }
  }

  async function triggerGarminWatchSync() {
    if (syncWatchBusy || backfillBusy) return;
    setBusy(true);
    setSyncWatchBusy(true);
    setBackfillProgress({
      phase: "fetching",
      page: 1,
      fetched: 0,
      message: "Syncing watch activities & wellness…",
    });
    try {
      await invoke("sync_garmin_now");
      setAnalyticsData(null);
      setRecordsData(null);
      setExplorerData(null);
      setGearData(null);
      setSleepTake(null);
      setHrvTake(null);
      setSyncEpoch((e) => e + 1);
      await reload();
    } finally {
      setBusy(false);
      setSyncWatchBusy(false);
      setTimeout(() => setBackfillProgress(null), 1200);
    }
  }

  useEffect(() => {
    if (!isOnboarded || !state?.has_garmin_key) return;
    if (state.lifetime_backfill_completed !== false) return;
    if (autoBackfillTriggeredRef.current || backfillBusy) return;
    autoBackfillTriggeredRef.current = true;
    void handleFullHistoryBackfill();
  }, [isOnboarded, state?.has_garmin_key, state?.lifetime_backfill_completed, backfillBusy]);

  useEffect(() => {
    const unlistenDelta = listen<{ delta: string }>("coach:delta", (event) => {
      if (coachBusyTurnRef.current == null || coachBusyTurnRef.current !== activeCoachTurnRef.current) {
        return;
      }
      const delta = event.payload?.delta ?? "";
      if (!delta) return;
      setLiveToolLabel(null);
      setMessages((prev) => {
        if (prev.length === 0) return prev;
        const next = [...prev];
        const last = next[next.length - 1];
        if (last.role === "assistant") {
          next[next.length - 1] = { ...last, text: last.text + delta };
        }
        return next;
      });
    });

    const unlistenTool = listen<{ tool: string; label: string; active: boolean }>(
      "coach:tool_status",
      (event) => {
        if (coachBusyTurnRef.current == null || coachBusyTurnRef.current !== activeCoachTurnRef.current) {
          return;
        }
        setLiveToolLabel(event.payload?.active ? event.payload.label : null);
      }
    );

    const unlistenRecords = listen<RecordsProgressEvent>("records-progress", (event) => {
      if (event.payload) {
        setRecordsProgress(event.payload);
      }
    });

    const unlistenBackfill = listen<BackfillProgressEvent>("backfill-progress", (event) => {
      if (event.payload) {
        setBackfillProgress(event.payload);
      }
    });

    return () => {
      void unlistenDelta.then((f) => f());
      void unlistenTool.then((f) => f());
      void unlistenRecords.then((f) => f());
      void unlistenBackfill.then((f) => f());
    };
  }, []);

  const weeklyBars = useMemo(() => {
    if (!state) return [];
    const now = new Date();
    const out: { label: string; km: number; runs: number }[] = [];
    for (let i = 6; i >= 0; i--) {
      const d = new Date(now);
      d.setDate(now.getDate() - i);
      const key = toLocalIsoDate(d);
      const dayActs = state.activities.filter(
        (a) => a.start_iso.slice(0, 10) === key && a.type_key.toLowerCase().includes("run")
      );
      out.push({
        label: d.toLocaleDateString(undefined, { weekday: "short" }),
        km: dayActs.reduce((acc, a) => acc + a.distance_m / 1000, 0),
        runs: dayActs.length,
      });
    }
    return out;
  }, [state]);

  const autoRhrMedian30d = useMemo(() => {
    if (!state) return null;
    const cutoff = new Date();
    cutoff.setDate(cutoff.getDate() - 30);
    const cutoffIso = toLocalIsoDate(cutoff);
    const vals = state.days
      .filter((d) => d.date >= cutoffIso)
      .map((d) => d.resting_hr)
      .filter((v): v is number => v != null && v > 0)
      .sort((a, b) => a - b);
    if (vals.length < 5) return null;
    const mid = Math.floor(vals.length / 2);
    if (vals.length % 2 === 0) {
      return Math.round((vals[mid - 1] + vals[mid]) / 2);
    }
    return vals[mid];
  }, [state]);

  const effectiveRhrBaseline = useMemo<
    { bpm: number; source: "manual_override" | "rolling_30d_median" } | null
  >(() => {
    const manual = state?.athlete_config.specs.restingHRBaseline;
    if (manual != null && manual > 0) {
      return { bpm: manual, source: "manual_override" };
    }
    if (autoRhrMedian30d != null && autoRhrMedian30d > 0) {
      return { bpm: autoRhrMedian30d, source: "rolling_30d_median" };
    }
    return null;
  }, [state, autoRhrMedian30d]);

  const todayIsoForEffects = toLocalIsoDate(new Date());
  const todayDayForEffects = state?.days.find((d) => d.date === todayIsoForEffects) ?? state?.days[0];
  const todayHasSleepForEffects =
    (todayDayForEffects?.sleep_seconds ?? todayDayForEffects?.sleep_duration_sec ?? 0) > 0;

  useEffect(() => {
    isMountedRef.current = true;
    return () => {
      isMountedRef.current = false;
    };
  }, []);

  const BRIEFING_IPC_TIMEOUT_MS = 35_000;

  async function invokeDailyBriefingWithTimeout(
    forceRefresh: boolean
  ): Promise<DailyBriefingRecord> {
    let timeoutId: number | undefined;
    const timeoutPromise = new Promise<never>((_, reject) => {
      timeoutId = window.setTimeout(() => {
        reject(new Error("Daily briefing request timed out. Tap Regenerate to retry."));
      }, BRIEFING_IPC_TIMEOUT_MS);
    });
    try {
      return await Promise.race([
        invoke<DailyBriefingRecord>("get_or_generate_daily_briefing", { forceRefresh }),
        timeoutPromise,
      ]);
    } finally {
      if (timeoutId !== undefined) {
        window.clearTimeout(timeoutId);
      }
    }
  }

  useEffect(() => {
    if (
      !isOnboarded ||
      !state?.has_gemini_key ||
      tab !== "today"
    ) {
      return;
    }
    if (
      briefing &&
      briefing.date === todayIsoForEffects &&
      (briefing.had_sleep || !todayHasSleepForEffects)
    ) {
      return;
    }
    const attemptKey = `${todayIsoForEffects}:${todayHasSleepForEffects ? "1" : "0"}`;
    if (briefingAttemptedRef.current === attemptKey) {
      return;
    }
    briefingAttemptedRef.current = attemptKey;
    const reqId = ++briefingReqIdRef.current;
    setBriefingBusy(true);
    setBriefingError(null);
    void invokeDailyBriefingWithTimeout(false)
      .then((res) => {
        if (isMountedRef.current && reqId === briefingReqIdRef.current) {
          setBriefing(res);
        }
      })
      .catch((err) => {
        if (reqId === briefingReqIdRef.current) {
          briefingAttemptedRef.current = null;
          if (isMountedRef.current) {
            setBriefingError(err instanceof Error ? err.message : String(err));
          }
        }
      })
      .finally(() => {
        if (isMountedRef.current && reqId === briefingReqIdRef.current) {
          setBriefingBusy(false);
        }
      });
  }, [
    isOnboarded,
    Boolean(state?.has_gemini_key),
    tab,
    todayIsoForEffects,
    todayHasSleepForEffects,
    briefing?.date,
    briefing?.had_sleep,
  ]);

  useEffect(() => {
    if (!isOnboarded || !state?.has_garmin_key || tab !== "today") {
      return;
    }
    if (bbRefreshAttemptedRef.current === todayIsoForEffects) {
      return;
    }
    bbRefreshAttemptedRef.current = todayIsoForEffects;
    let cancelled = false;
    void invoke<DayRecord | null>("refresh_today_body_battery")
      .then((updated) => {
        if (cancelled || !updated) return;
        setState((prev) => {
          if (!prev) return prev;
          const idx = prev.days.findIndex((d) => d.date === updated.date);
          const nextDays =
            idx >= 0
              ? prev.days.map((d, i) => (i === idx ? updated : d))
              : [updated, ...prev.days];
          return { ...prev, days: nextDays };
        });
      })
      .catch(() => {
        // Silent background Body Battery refresh failure does not block Today view
      });
    return () => {
      cancelled = true;
    };
  }, [state?.has_garmin_key, state?.settings.profile_onboarded, tab, todayIsoForEffects]);

  useEffect(() => {
    if (!state || !cloudSyncStatus?.connected || startupCloudSyncTriggeredRef.current) {
      return;
    }
    startupCloudSyncTriggeredRef.current = true;
    let cancelled = false;
    void (async () => {
      try {
        const report = await invoke<CloudSyncReport>("sync_google_drive_now");
        if (cancelled) return;
        try {
          const nextStatus = await invoke<CloudSyncStatus>("get_cloud_sync_status");
          if (!cancelled) setCloudSyncStatus(nextStatus);
        } catch {
          // ignore status refresh failure
        }
        if (report.pulled.length > 0 && !cancelled) {
          await reload();
        }
      } catch {
        // Non-blocking startup sync
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [state, cloudSyncStatus?.connected]);

  if (!state || !draftConfig) {
    if (bootstrapError) {
      return (
        <div className="main">
          <div className="card" style={{ maxWidth: 560, margin: "40px auto" }}>
            <h3 style={{ marginTop: 0 }}>Failed to load 1Hz</h3>
            <p className="key-status-err" style={{ marginBottom: 14 }}>
              {bootstrapError}
            </p>
            <button className="primary" onClick={() => void reload()}>
              Retry
            </button>
          </div>
        </div>
      );
    }
    return <div className="main">Loading 1Hz…</div>;
  }

  const shouldShowOnboarding =
    showOnboarding || state.user_profile?.onboarding_completed === false;

  handleBackRef.current = () => {
    if (showUtilityMenu) {
      setShowUtilityMenu(false);
      return "consumed";
    }
    if (closeActiveExpandedChart()) return "consumed";
    if (closeActiveCalendarOverlay()) return "consumed";
    if (showToolsMenu) {
      setShowToolsMenu(false);
      return "consumed";
    }
    if (showModelPopover) {
      setShowModelPopover(false);
      return "consumed";
    }
    if (Object.values(expandedDiffIds).some(Boolean)) {
      setExpandedDiffIds({});
      return "consumed";
    }
    if (envelopeModalOpen) {
      if (!envelopeBusy) setEnvelopeModalOpen(false);
      return "consumed";
    }
    if (confirmCleanSlate) {
      if (!cleanSlateBusy) setConfirmCleanSlate(false);
      return "consumed";
    }
    if (showOnboarding && state.user_profile?.onboarding_completed) {
      setShowOnboarding(false);
      return "consumed";
    }
    if (selectedActivity) {
      setSelectedActivity(null);
      if (detailReturnTab !== "activities") {
        skipHistoryPushRef.current = true;
        setTab(detailReturnTab);
      }
      return "consumed";
    }
    while (navHistoryRef.current.length > 0) {
      const prev = navHistoryRef.current.pop()!;
      if (prev !== tab) {
        skipHistoryPushRef.current = true;
        setTab(prev);
        return "consumed";
      }
    }
    if (tab !== "today") {
      skipHistoryPushRef.current = true;
      setTab("today");
      return "consumed";
    }
    return "root";
  };

  if (shouldShowOnboarding) {
    const defaultProfile = state.user_profile ?? {
      athlete_type: "runner" as const,
      onboarding_completed: false,
      runner_config: {
        primary_distance: null,
        hr_first_governor: true,
        pace_floor_sec_per_km: null,
        z2_range_bpm: null,
        z3_range_bpm: null,
        lthr_bpm: null,
      },
      hyrox_config: {
        division: null,
        watch_logging_mode: null,
        target_total_time_sec: null,
        fresh_1km_pace_sec: null,
        compromised_1km_target_sec: null,
        weak_stations: [],
      },
    };
    return (
      <OnboardingWizard
        key={onboardingKey}
        initialConfig={draftConfig}
        initialProfile={defaultProfile}
        initialModelSettings={state.model_settings}
        initialFirstUseState={state.first_use_state}
        hasGarminKey={state.has_garmin_key}
        hasGeminiKey={state.has_gemini_key}
        canDismiss={Boolean(state.user_profile?.onboarding_completed)}
        isMobilePlatform={isMobilePlatform}
        defaultMobileGoogleClientId={
          cloudSyncStatus?.client_id?.trim() || ANDROID_BUILD_DEFAULT_GOOGLE_CLIENT_ID
        }
        cloudSyncStatus={cloudSyncStatus}
        googleClientIdInput={googleClientIdInput}
        googleClientSecretInput={googleClientSecretInput}
        onGoogleClientIdChange={setGoogleClientIdInput}
        onGoogleClientSecretChange={setGoogleClientSecretInput}
        onCloudSyncStatusChange={setCloudSyncStatus}
        onReload={reload}
        onDismiss={() => setShowOnboarding(false)}
        onComplete={async () => {
          setShowOnboarding(false);
          setMessages([]);
          setCoachError(null);
          await reload();
          setTab("coach");
        }}
        onCloudRestoreComplete={async (fresh) => {
          setShowOnboarding(false);
          setMessages([]);
          setCoachError(null);
          setDismissedMissingKeysBanner(false);
          const resolved = fresh ?? (await reload());
          setTab("today");
          const activityCount =
            resolved?.total_activities_count ?? resolved?.activities.length ?? 0;
          if (resolved?.has_garmin_key && activityCount === 0) {
            if (resolved.lifetime_backfill_completed === false) {
              autoBackfillTriggeredRef.current = true;
              void handleFullHistoryBackfill();
            } else {
              void triggerGarminWatchSync();
            }
          }
        }}
      />
    );
  }

  if (!state.has_garmin_key && !state.user_profile?.onboarding_completed) {
    return (
      <div className="onboarding card">
        {onboardStep === 1 && (
          <>
            <h2>Welcome to 1Hz</h2>
            <p className="muted">
              Your Garmin training, sleep, HRV, and deterministic readiness analyst — private on your PC.
            </p>
            <button className="primary" onClick={() => setOnboardStep(2)}>
              Continue
            </button>
          </>
        )}
        {onboardStep === 2 && (
          <>
            <h2>Connect Your Watch</h2>
            <p className="muted">Paste your Garmin Connect Personal API Key (saved locally in credentials.json).</p>
            <input
              type="password"
              placeholder="Personal API key"
              value={garminKeyInput}
              onChange={(e) => setGarminKeyInput(e.target.value)}
            />
            <div style={{ display: "flex", gap: 10, marginTop: 14 }}>
              <button className="secondary" onClick={() => setOnboardStep(1)}>Back</button>
              <button
                className="primary"
                disabled={!garminKeyInput.trim()}
                onClick={async () => {
                  await invoke("save_garmin_key", { key: garminKeyInput.trim() });
                  setGarminKeyInput("");
                  setOnboardStep(3);
                  await reload();
                }}
              >
                Connect
              </button>
            </div>
          </>
        )}
      </div>
    );
  }

  if (!state.settings.profile_onboarded && onboardStep === 3) {
    return (
      <div className="onboarding card">
        <h2>Athlete Profile & Guardrails</h2>
        <p className="muted">Configure your specs and guardrails in metric units, or skip for now.</p>
        <div className="form-row">
          <div>
            <label className="muted">Display Name</label>
            <input
              value={draftConfig.specs.displayName}
              onChange={(e) =>
                setDraftConfig({ ...draftConfig, specs: { ...draftConfig.specs, displayName: e.target.value } })
              }
            />
          </div>
          <div>
            <label className="muted">Weight (kg)</label>
            <input
              type="number"
              value={draftConfig.specs.weightKg ?? ""}
              onChange={(e) =>
                setDraftConfig({
                  ...draftConfig,
                  specs: { ...draftConfig.specs, weightKg: e.target.value ? Number(e.target.value) : null },
                })
              }
            />
          </div>
        </div>
        <div style={{ display: "flex", justifyContent: "flex-end", gap: 10 }}>
          <button
            className="secondary"
            onClick={async () => {
              await invoke("save_athlete_config", { config: state.athlete_config });
              await reload();
            }}
          >
            Skip for Now
          </button>
          <button
            className="primary"
            onClick={async () => {
              await invoke("save_athlete_config", { config: draftConfig });
              await reload();
            }}
          >
            Save & Continue
          </button>
        </div>
      </div>
    );
  }

  const hyroxEnabled = isHyroxDisciplineEnabled(state.user_profile, state.athlete_config);
  const r = state.readiness_state;
  const briefingVerdict = r ? deriveBriefingVerdictStrip(r) : null;
  const todayIso = toLocalIsoDate(new Date());
  const todayDay = state.days.find((d) => d.date === todayIso) ?? state.days[0];
  const latestRun = state.activities.find((a) => a.type_key.toLowerCase().includes("run")) ?? state.activities[0];
  const pillClass = !r
    ? "amber"
    : r.prescription_summary.decision === "CROSS_TRAIN"
    ? "blue"
    : !r.gatekeeper.run_permitted
    ? "red"
    : r.gatekeeper.caution_flags.length > 0
    ? "amber"
    : "green";

  const recentDaysAsc = [...state.days].slice(0, 14).reverse();
  const hrvValues7d = [...state.days]
    .slice(0, 7)
    .reverse()
    .map((d) => d.hrv_last_night)
    .filter((v): v is number => v != null && v > 0);
  const hrvSeriesPoints = recentDaysAsc
    .map((d) => d.hrv_last_night)
    .filter((v): v is number => v != null && v > 0);
  const rhrSeriesPoints = recentDaysAsc
    .map((d) => d.resting_hr)
    .filter((v): v is number => v != null && v > 0);
  const stressSeriesPoints = recentDaysAsc
    .map((d) => d.stress_avg)
    .filter((v): v is number => v != null && v >= 0);
  const stepsSeriesPoints = recentDaysAsc
    .map((d) => d.steps)
    .filter((v): v is number => v != null && v >= 0);

  const sleepSeconds = todayDay ? (todayDay.sleep_seconds ?? todayDay.sleep_duration_sec ?? null) : null;
  const sleepStartHhMm = extractHhMm(todayDay?.sleep_start);
  const sleepEndHhMm = extractHhMm(todayDay?.sleep_end);
  const sleepStageTotal =
    (todayDay?.sleep_deep_sec ?? 0) +
    (todayDay?.sleep_light_sec ?? 0) +
    (todayDay?.sleep_rem_sec ?? 0) +
    (todayDay?.sleep_awake_sec ?? 0);
  const hrvStatusBadge = formatHrvStatus(todayDay?.hrv_status);
  const hrv7dAvg =
    todayDay?.hrv_weekly_avg ??
    (hrvValues7d.length > 0
      ? Math.round(hrvValues7d.reduce((a, b) => a + b, 0) / hrvValues7d.length)
      : null);

  async function handleRegenerateBriefing() {
    const reqId = ++briefingReqIdRef.current;
    setBriefingBusy(true);
    setBriefingError(null);
    try {
      const fresh = await invokeDailyBriefingWithTimeout(true);
      if (isMountedRef.current && reqId === briefingReqIdRef.current) {
        setBriefing(fresh);
      }
    } catch (err) {
      if (isMountedRef.current && reqId === briefingReqIdRef.current) {
        setBriefingError(err instanceof Error ? err.message : String(err));
      }
    } finally {
      if (isMountedRef.current && reqId === briefingReqIdRef.current) {
        setBriefingBusy(false);
      }
    }
  }

  async function openEditEnvelopeModal() {
    setEnvelopeError(null);
    setEnvelopeBusy(true);
    setEnvelopeModalOpen(true);
    try {
      const plan = await invoke<PlanFile>("get_plan_file");
      setEnvPhase(plan.envelope.mesocycle_phase || "aerobic_reentry");
      setEnvMaxWeeklyKm(String(plan.envelope.max_weekly_km));
      setEnvMaxSingleKm(String(plan.envelope.max_single_run_km));
      setEnvMinHours(String(plan.envelope.min_hours_between_runs));
      setEnvWalkHrCap(
        plan.envelope.walk_hr_cap_bpm != null ? String(plan.envelope.walk_hr_cap_bpm) : "110"
      );
      const sessionHr =
        r?.prescription_summary.hr_ceiling_bpm ??
        state?.athlete_config.specs.vt1CeilingBPM ??
        state?.athlete_config.medical.easyHRCeilingBPM ??
        142;
      setEnvSessionHrCap(String(sessionHr));
    } catch (err) {
      setEnvelopeError(err instanceof Error ? err.message : String(err));
    } finally {
      setEnvelopeBusy(false);
    }
  }

  async function saveEnvelopeEdits() {
    const maxWeekly = Number(envMaxWeeklyKm);
    const maxSingle = Number(envMaxSingleKm);
    const minHours = Number(envMinHours);
    const walkHr = parseOptionalNum(envWalkHrCap);
    const sessionHr = parseOptionalNum(envSessionHrCap);
    if (!Number.isFinite(maxWeekly) || maxWeekly <= 0) {
      setEnvelopeError("Weekly cap must be greater than 0 km.");
      return;
    }
    if (!Number.isFinite(maxSingle) || maxSingle <= 0) {
      setEnvelopeError("Single-run cap must be greater than 0 km.");
      return;
    }
    if (!Number.isFinite(minHours) || minHours < 0) {
      setEnvelopeError("Minimum hours between runs cannot be negative.");
      return;
    }
    setEnvelopeBusy(true);
    setEnvelopeError(null);
    try {
      await invoke("save_plan_envelope", {
        mesocyclePhase: envPhase,
        maxWeeklyKm: maxWeekly,
        maxSingleRunKm: maxSingle,
        minHoursBetweenRuns: minHours,
        walkHrCapBpm: walkHr ? Math.round(walkHr) : null,
        sessionHrCapBpm: sessionHr ? Math.round(sessionHr) : null,
      });
      await reload();
      setEnvelopeModalOpen(false);
    } catch (err) {
      setEnvelopeError(err instanceof Error ? err.message : String(err));
    } finally {
      setEnvelopeBusy(false);
    }
  }

  const modelSettings: ModelSettings = state.model_settings ?? {
    global_model_id: "gemini-4-hydrogen",
    global_thinking_level: "MEDIUM",
    coach_model_override_id: null,
    coach_thinking_override: null,
  };
  const firstUseState = state.first_use_state ?? {
    stage: state.needs_initial_coach_setup ? ("intake" as FirstUseStage) : ("active" as FirstUseStage),
    auto_calibrate_after_first_sync: true,
    queued_intake_files: [],
    history_summary_markdown: null,
    updated_at: "",
  };
  const firstUseStage: FirstUseStage = firstUseState.stage;
  const isGuidedFirstUse = firstUseStage !== "active";

  const hasCoachOverride =
    modelSettings.coach_model_override_id != null || modelSettings.coach_thinking_override != null;
  const effectiveCoachModelId =
    modelSettings.coach_model_override_id ?? modelSettings.global_model_id;
  const effectiveCoachThinking =
    modelSettings.coach_thinking_override ?? modelSettings.global_thinking_level;
  const coachPillText = hasCoachOverride
    ? `Override: ${shortModelName(effectiveCoachModelId)} ${thinkingLabel(effectiveCoachThinking)}`
    : `Global (${shortModelName(modelSettings.global_model_id)} ${thinkingLabel(modelSettings.global_thinking_level)})`;

  async function handleGoogleDriveSignIn() {
    setCloudSyncBusy(true);
    setCloudSyncError(null);
    setCloudSyncActionMsg(null);
    try {
      const nextStatus = await invoke<CloudSyncStatus>("sign_in_google_drive", {
        clientId: googleClientIdInput.trim() || cloudSyncStatus?.client_id?.trim() || "",
        clientSecret: isMobilePlatform
          ? null
          : googleClientSecretInput.trim()
          ? googleClientSecretInput.trim()
          : null,
      });
      setCloudSyncStatus(nextStatus);
      setGoogleClientSecretInput("");
      setCloudSyncActionMsg("Connected to Google Drive appDataFolder.");
      await reload();
    } catch (err) {
      setCloudSyncError(err instanceof Error ? err.message : String(err));
    } finally {
      setCloudSyncBusy(false);
    }
  }

  async function handleCopyPacket() {
    const packet = await invoke<string>("build_coach_packet", { draftPrompt: chatInput });
    await navigator.clipboard.writeText(packet);
    setCopiedPacket(true);
    setTimeout(() => setCopiedPacket(false), 1500);
  }

  function handleStopCoach() {
    activeCoachTurnRef.current += 1;
    coachBusyTurnRef.current = null;
    setBusy(false);
    setLiveToolLabel(null);
  }

  async function sendPrompt(
    promptText: string,
    opts?: {
      hiddenInUI?: boolean;
      stageLabel?: string;
      planningMode?: boolean;
      displayText?: string;
      streamingDisplayText?: string;
      audioAttachment?: InlineAudioAttachment;
    }
  ) {
    const trimmed = promptText.trim();
    if ((!trimmed && !opts?.audioAttachment) || busy) return;
    const durSec = opts?.audioAttachment?.duration_sec;
    const voiceMarker = durSec != null ? `[Voice check-in (${durSec}s)]` : "[Voice check-in]";
    const storedText = opts?.audioAttachment
      ? trimmed
        ? `${trimmed}\n${voiceMarker}`
        : voiceMarker
      : trimmed;
    const voiceDisplay = durSec != null ? `🎤 Voice check-in (${durSec}s)` : "🎤 Voice check-in";
    const resolvedDisplayText =
      opts?.displayText ??
      (opts?.audioAttachment ? (trimmed ? `${trimmed}\n${voiceDisplay}` : voiceDisplay) : undefined);

    const turnId = ++activeCoachTurnRef.current;
    coachBusyTurnRef.current = turnId;
    setCoachError(null);
    const historySnapshot = messages
      .filter((m) => m.text.trim().length > 0)
      .map((m) => ({ role: m.role, text: m.text }));
    const initialDisplay = opts?.streamingDisplayText ?? resolvedDisplayText;
    const userMsgIndex = messages.length;
    setMessages((prev) => [
      ...prev,
      {
        role: "user",
        text: storedText,
        displayText: initialDisplay,
        hiddenInUI: opts?.hiddenInUI,
        stageLabel: opts?.stageLabel,
      },
      { role: "assistant", text: "" },
    ]);
    setBusy(true);
    setLiveToolLabel(null);
    try {
      const res = await invoke<{
        mode: string;
        text?: string;
        packet?: string;
        proposals?: CoachUpdateProposal[];
        calendar_action_proposals?: CalendarActionProposal[];
        post_run_context_updated?: boolean;
        last_turn_prompt_tokens?: number;
        last_turn_cached_tokens?: number;
        thread_prompt_tokens?: number;
      }>("send_coach_message", {
        prompt: trimmed,
        history: historySnapshot,
        planningMode: Boolean(opts?.planningMode),
        priorThreadPromptTokens: threadPromptTokens,
        audioAttachment: opts?.audioAttachment ?? null,
      });

      if (activeCoachTurnRef.current !== turnId) {
        return;
      }

      if (typeof res.last_turn_prompt_tokens === "number" && res.last_turn_prompt_tokens > 0) {
        setLastTurnPromptTokens(res.last_turn_prompt_tokens);
        setLastTurnCachedTokens(res.last_turn_cached_tokens ?? 0);
        if (typeof res.thread_prompt_tokens === "number") {
          setThreadPromptTokens(res.thread_prompt_tokens);
        } else {
          setThreadPromptTokens((prev) => prev + (res.last_turn_prompt_tokens ?? 0));
        }
      }

      const proposals = res.proposals ?? [];
      const calendarActionProposals = res.calendar_action_proposals ?? [];
      setMessages((prev) => {
        const next = [...prev];
        if (resolvedDisplayText && userMsgIndex < next.length && next[userMsgIndex].role === "user") {
          next[userMsgIndex] = { ...next[userMsgIndex], displayText: resolvedDisplayText };
        }
        const idx = next.length - 1;
        if (idx >= 0 && next[idx].role === "assistant") {
          if (res.mode === "gemini_api") {
            next[idx] = {
              role: "assistant",
              text: res.text || next[idx].text,
              proposals,
              calendar_action_proposals: calendarActionProposals,
            };
          } else {
            if (res.packet) void navigator.clipboard.writeText(res.packet);
            next[idx] = {
              role: "assistant",
              text: "No Gemini API key is configured. Your complete Markdown Coach Packet has been copied to the clipboard — paste it into any AI chat.",
            };
          }
        }
        persistChatHistory(next);
        return next;
      });
      if (res.post_run_context_updated || calendarActionProposals.length > 0) {
        void reload();
      }
      const firstPendingId =
        proposals.find((p) => p.status === "pending_user_approval")?.id ??
        calendarActionProposals.find((p) => p.status === "pending")?.id;
      if (firstPendingId) {
        requestAnimationFrame(() => {
          requestAnimationFrame(() => {
            document
              .getElementById(`proposal-${firstPendingId}`)
              ?.scrollIntoView({ behavior: "smooth", block: "start" });
          });
        });
      }
    } catch (err) {
      if (activeCoachTurnRef.current !== turnId) {
        return;
      }
      const msg = err instanceof Error ? err.message : String(err);
      setCoachError(msg);
      setMessages((prev) => {
        const next = [...prev];
        if (resolvedDisplayText && userMsgIndex < next.length && next[userMsgIndex].role === "user") {
          next[userMsgIndex] = { ...next[userMsgIndex], displayText: resolvedDisplayText };
        }
        const idx = next.length - 1;
        if (idx >= 0 && next[idx].role === "assistant" && !next[idx].text) {
          next[idx] = { role: "assistant", text: `Error: ${msg}` };
        }
        persistChatHistory(next);
        return next;
      });
    } finally {
      if (activeCoachTurnRef.current === turnId) {
        coachBusyTurnRef.current = null;
        setBusy(false);
        setLiveToolLabel(null);
      }
    }
  }

  async function handleSendCoach() {
    const text = chatInput;
    setChatInput("");
    await sendPrompt(text);
  }

  function formatVoiceTimer(sec: number): string {
    const clamped = Math.max(0, Math.min(MAX_VOICE_DURATION_SEC, Math.floor(sec)));
    const m = Math.floor(clamped / 60);
    const s = clamped % 60;
    return `${String(m).padStart(2, "0")}:${String(s).padStart(2, "0")}`;
  }

  async function submitRecordedVoiceClip(clip: RecordedVoiceClip) {
    const note = chatInput.trim();
    setChatInput("");
    await sendPrompt(note, {
      audioAttachment: {
        mime_type: clip.mimeType,
        data_base64: clip.dataBase64,
        duration_sec: clip.durationSec,
      },
    });
  }

  async function startVoiceCheckIn() {
    if (busy || voiceRecording || voiceProcessing) return;
    setCoachError(null);
    setVoiceElapsedSec(0);
    try {
      const session = await startVoiceRecording({
        onTick: (sec) => setVoiceElapsedSec(sec),
        onAutoStop: (clip) => {
          voiceSessionRef.current = null;
          setVoiceRecording(false);
          setVoiceElapsedSec(0);
          setVoiceProcessing(false);
          void submitRecordedVoiceClip(clip);
        },
        onError: (msg) => {
          voiceSessionRef.current = null;
          setVoiceRecording(false);
          setVoiceElapsedSec(0);
          setVoiceProcessing(false);
          setCoachError(msg);
        },
      });
      voiceSessionRef.current = session;
      setVoiceRecording(true);
    } catch (err) {
      setVoiceRecording(false);
      setVoiceElapsedSec(0);
      setCoachError(err instanceof Error ? err.message : String(err));
    }
  }

  function cancelVoiceCheckIn() {
    voiceSessionRef.current?.cancel();
    voiceSessionRef.current = null;
    setVoiceRecording(false);
    setVoiceElapsedSec(0);
    setVoiceProcessing(false);
  }

  async function finishAndSendVoiceCheckIn() {
    const session = voiceSessionRef.current;
    if (!session || voiceProcessing) return;
    voiceSessionRef.current = null;
    setVoiceProcessing(true);
    try {
      const clip = await session.stop();
      setVoiceRecording(false);
      setVoiceElapsedSec(0);
      if (clip) {
        await submitRecordedVoiceClip(clip);
      }
    } catch (err) {
      setVoiceRecording(false);
      setVoiceElapsedSec(0);
      setCoachError(err instanceof Error ? err.message : String(err));
    } finally {
      setVoiceProcessing(false);
    }
  }

  function triggerVoiceCheckInFromToday() {
    pendingVoiceCheckInRef.current = true;
    setTab("coach");
  }

  async function analyzeInCoach(activity: ActivityRecord) {
    setTab("coach");
    const loadedCurrent =
      selectedActivity?.activity.garmin_id === activity.garmin_id ? selectedActivity.track : null;
    if (!loadedCurrent || (loadedCurrent.parser_version ?? 0) < 3) {
      try {
        const refreshed = await invoke<ActivityDetailPayload>("get_activity_detail", {
          activityId: activity.garmin_id,
        });
        if (selectedActivity?.activity.garmin_id === activity.garmin_id) {
          setSelectedActivity(refreshed);
        }
      } catch {
        // Non-fatal: proceed to Coach with cached or summary data
      }
    }
    const nameLabel = activity.name || activity.type_key;
    const dateLabel = activity.start_iso.slice(0, 10);
    const family = classifySportFamily(activity.type_key);
    const swimSlot = state?.athlete_config.availability.crossTrainingProfile?.find(
      (s) => s.modality === "swimming"
    );
    const swimOffsetNote =
      swimSlot?.hrOffsetBpm != null
        ? ` Reference the athlete's configured swim HR offset (${swimSlot.hrOffsetBpm} bpm vs running HR zones).`
        : "";

    let sportInstructions: string;
    if (family === "swimming") {
      sportInstructions =
        `This is a swimming session (${activity.type_key}). Fetch swim_summary, swim_lengths, laps, 1Hz HR telemetry, feel_matrix, and garmin_notes via get_activity_detail. ` +
        `Use ONLY min/100m pace, distance in meters, pool length, active vs. rest lengths/time, stroke type, stroke count/rate, SWOLF, and HR.` +
        swimOffsetNote +
        ` Do NOT use min/km, km/h, running cadence (spm), ground contact time, stance balance, or running shoe/Sweat Matrix/Tempe questions.`;
    } else if (family === "cycling") {
      sportInstructions =
        `This is a cycling session (${activity.type_key}). Fetch laps and 1Hz telemetry via get_activity_detail. ` +
        `Evaluate speed in km/h, power (W), cadence (rpm), elevation gain, cardiac drift/HR zones, Garmin Connect notes if any, and readiness/plan alignment.`;
    } else if (family === "strength_hiit" || family === "other_cardio") {
      sportInstructions =
        `This is a ${family === "strength_hiit" ? "strength/HIIT/mobility" : "cross-training/cardio"} session (${activity.type_key}). Fetch telemetry via get_activity_detail. ` +
        `Focus on duration, HR zones, aerobic/anaerobic training effect, training load, Garmin Connect notes, and systemic/muscular recovery impact (do NOT apply running pace floors or min/km).`;
    } else {
      sportInstructions =
        `Evaluate per-km pacing (min/km), VT1/VT2 adherence, Pw:Hr/Pa:Hr cardiac decoupling, cadence, GCT, stance balance, Sweat Matrix & Tempe context, Garmin Connect notes if any, and interpret against my active plan and readiness context.`;
    }

    const prompt = `Analyze my activity "${nameLabel}" on ${dateLabel} (activity_id: ${activity.garmin_id}, type: ${activity.type_key}) in detail using get_activity_detail. ${sportInstructions}`;
    await sendPrompt(prompt, {
      streamingDisplayText: `Analyzing activity: ${nameLabel} (${dateLabel})…`,
      displayText: `Analyze: ${nameLabel} (${dateLabel})`,
    });
  }

  async function handleAskCoachSwapSession(session: PlanSession) {
    setTab("coach");
    const titleLabel =
      session.title?.trim() || session.purpose?.trim() || session.type.replace(/_/g, " ");
    const dist = session.target.distance_km.filter((v) => v > 0).map((v) => v.toFixed(1)).join("-");
    const dur = session.target.duration_min.filter((v) => v > 0).map((v) => Math.round(v)).join("-");
    const noteClause = session.notes?.trim() ? ` Notes: ${session.notes.trim()}.` : "";
    const prompt =
      `The athlete wants to swap or adjust the planned session "${titleLabel}" (\`${session.id}\`) scheduled on ${session.date} ` +
      `(typology: ${session.type}, distance: ${dist || "open"} km, duration: ${dur || "open"} min, HR cap: <= ${session.hr_cap_bpm} bpm).${noteClause} ` +
      `First call get_readiness_and_plan to inspect the latest plan.json, readiness gatekeeper, and athlete availability/spacing constraints. ` +
      `Then propose a compliant session swap or rescheduling option (respecting hard blocks, min_hours_between_runs, and active guardrails) ` +
      `and deliver it via propose_calendar_action so the athlete receives a 1-click Apply to Calendar card.`;
    await sendPrompt(prompt, {
      streamingDisplayText: `Swap session: ${titleLabel} (${session.date})`,
      displayText: `Swap session: ${titleLabel} (${session.date})`,
    });
  }

  async function openActivityDetail(activity: ActivityRecord) {
    setDetailReturnTab("activities");
    setLoadingDetail(true);
    try {
      const detail = await invoke<ActivityDetailPayload>("get_activity_detail", {
        activityId: activity.garmin_id,
      });
      setSelectedActivity(detail);
    } finally {
      setLoadingDetail(false);
    }
  }

  async function openActivityById(activityId: number, fromTab: NavTab) {
    setDetailReturnTab(fromTab);
    setLoadingDetail(true);
    setTab("activities");
    try {
      const detail = await invoke<ActivityDetailPayload>("get_activity_detail", {
        activityId,
      });
      setSelectedActivity(detail);
    } finally {
      setLoadingDetail(false);
    }
  }

  async function refreshRecordsSummary() {
    if (recordsLoading) return;
    const reqId = ++recordsReqIdRef.current;
    setRecordsLoading(true);
    setRecordsError(null);
    setRecordsStatusMsg(null);
    setRecordsWarning(null);
    setRecordsProgress({
      processed: 0,
      total: 1,
      message: "Preparing PR candidate FIT downloads…",
    });
    try {
      const res = await invoke<RecordsPayload>("recompute_records_with_fit_prefetch");
      if (recordsReqIdRef.current === reqId) {
        setRecordsData(res);
        const newSuffix =
          res.newly_downloaded_fits && res.newly_downloaded_fits > 0
            ? ` (+${res.newly_downloaded_fits} new)`
            : "";
        setRecordsStatusMsg(
          `Updated · ${res.total_outdoor_runs} runs · ${res.scanned_fit_runs} with GPS FIT analysis${newSuffix}`
        );
        setRecordsWarning(res.prefetch_warning ?? null);
        void invoke<GearForensicsSnapshot>("get_gear_forensics", { includeRetired: true })
          .then((gear) => setGearData(gear))
          .catch(() => {});
      }
    } catch (err) {
      if (recordsReqIdRef.current === reqId) {
        setRecordsError(err instanceof Error ? err.message : String(err));
      }
    } finally {
      if (recordsReqIdRef.current === reqId) {
        setRecordsLoading(false);
        setRecordsProgress(null);
      }
    }
  }

  async function refreshExplorerSummary(filterOverride?: ExplorerSportFilter) {
    setExplorerLoading(true);
    setExplorerError(null);
    try {
      const res = await invoke<ExplorerSummaryPayload>("get_explorer_summary", {
        sportFilter: filterOverride ?? explorerFilter,
      });
      setExplorerData(res);
    } catch (err) {
      setExplorerError(err instanceof Error ? err.message : String(err));
    } finally {
      setExplorerLoading(false);
    }
  }

  async function handleStage1UploadFiles() {
    const selected = await open({
      multiple: true,
      filters: [{ name: "Intake Docs (.pdf, .fit, .txt, .md)", extensions: ["pdf", "fit", "txt", "md"] }],
    });
    if (!selected) return;
    const paths = Array.isArray(selected) ? selected : [selected];
    setBusy(true);
    setCoachError(null);
    try {
      for (const p of paths) {
        if (typeof p === "string" && p.trim()) {
          await invoke("queue_intake_file", { sourcePath: p });
        }
      }
      await reload();
    } catch (err) {
      setCoachError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  }

  async function handleRemoveQueuedFile(fileId: string) {
    setBusy(true);
    try {
      await invoke("remove_intake_file", { fileId });
      await reload();
    } finally {
      setBusy(false);
    }
  }

  async function handleContinueToProfileSynthesis() {
    setBusy(true);
    setCoachError(null);
    try {
      const count = firstUseState.queued_intake_files.length;
      if (state?.engine_mode !== "gemini_api") {
        const proposal = await invoke<CoachUpdateProposal>("build_local_profile_proposal");
        await reload();
        setMessages((prev) => [
          ...prev,
          {
            role: "user",
            text: "",
            hiddenInUI: true,
            stageLabel: "Stage 2 · Local Baseline Profile",
          },
          {
            role: "assistant",
            text:
              count > 0
                ? `Here is your local baseline **COACH_PROFILE.md** synthesized from your onboarding settings. (${count} uploaded file(s) remain queued until a Gemini API key is configured in Settings.)`
                : "Here is your local baseline **COACH_PROFILE.md** synthesized from your onboarding settings.",
            proposals: [proposal],
          },
        ]);
        requestAnimationFrame(() => {
          requestAnimationFrame(() => {
            document
              .getElementById(`proposal-${proposal.id}`)
              ?.scrollIntoView({ behavior: "smooth", block: "start" });
          });
        });
        return;
      }

      await invoke("advance_first_use_stage", { stage: "profile_approval" });
      await reload();
      const fileSummary =
        count > 0
          ? `I uploaded ${count} file(s) for intake (${firstUseState.queued_intake_files.map((f) => f.file_name).join(", ")}). `
          : "I have no additional files to upload right now. ";
      const prompt = `${fileSummary}Please review my onboarding profile, ask about or clarify my advanced guardrails (HR-First Governor, Hard Pace Floor, rest spacing), and prepare ONE consolidated COACH_PROFILE.md proposal (including structured profile_thresholds) for my approval.`;
      setBusy(false);
      await sendPrompt(prompt, {
        hiddenInUI: true,
        stageLabel: "Stage 2 · Synthesizing Athlete Profile",
      });
    } catch (err) {
      setCoachError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  }

  async function handleRunHistorySyncStage(runGarminSync: boolean) {
    setBusy(true);
    setCoachError(null);
    setSyncProgressMsg(
      runGarminSync
        ? "Downloading Garmin lifetime activity history, 365-day wellness metrics, and auto-calibrating baselines…"
        : "Analyzing local training history and calibrating baselines…"
    );
    try {
      const res = await invoke<{ summary_markdown?: string; synced_activities?: number }>(
        "complete_history_sync_stage",
        { runGarminSync }
      );
      setSyncProgressMsg(null);
      await reload();
      const summaryMd = (res?.summary_markdown ?? "").trim();
      const countText =
        typeof res?.synced_activities === "number"
          ? `Your Garmin history sync is complete (${res.synced_activities} activities indexed).`
          : "Your Garmin history & baseline calibration is complete.";
      const auditText = summaryMd
        ? `${countText}\n\n${summaryMd}\n\nWould you like to continue with your historical block rhythm above, or adjust your weekly structure, rest spacing, or mesocycle wave before I draft your consolidated training plan?`
        : `${countText}\n\nReady to confirm your preferred block structure and draft your consolidated training plan.`;
      setMessages((prev) => [
        ...prev,
        {
          role: "user",
          text: "",
          hiddenInUI: true,
          stageLabel: "Stage 3 · History & Block Audit",
          anchorId: "stage-3-block-audit-divider",
        },
        {
          role: "assistant",
          text: auditText,
          anchorId: "stage-3-block-audit-response",
          isStage3Audit: true,
        },
      ]);
      requestAnimationFrame(() => {
        document
          .getElementById("stage-3-block-audit-divider")
          ?.scrollIntoView({ behavior: "smooth", block: "start" });
      });
    } catch (err) {
      setSyncProgressMsg(null);
      setCoachError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  }

  async function handleRequestConsolidatedPlan(blockPreference: string) {
    const trimmed = blockPreference.trim();
    const prefText = trimmed
      ? `My preferred block structure / scheduling constraints: ${trimmed}. `
      : "Use a balanced progressive block structure suited to my recent history. ";
    await sendPrompt(
      `${prefText}Review my synced lifetime and 365-day history summary and propose ONE consolidated TRAINING_PLAN.md (with structured plan_json) for my approval.`,
      {
        hiddenInUI: true,
        stageLabel: "Stage 4 · Generating Initial Training Plan",
      }
    );
  }

  async function handleProposalDecision(msgIdx: number, propId: string, approve: boolean) {
    const targetProp = messages[msgIdx]?.proposals?.find((p) => p.id === propId);
    if (!targetProp) return;
    const wasProfileApproval =
      approve &&
      targetProp.target_file === "COACH_PROFILE.md" &&
      firstUseStage === "profile_approval";
    const wasPlanApproval =
      approve &&
      targetProp.target_file === "TRAINING_PLAN.md" &&
      firstUseStage === "plan_approval";
    if (approve) {
      await invoke("apply_coach_proposal", { proposal: targetProp });
      await reload();
    }
    setMessages((prev) => {
      const updated = prev.map((m, i) =>
        i !== msgIdx
          ? m
          : {
              ...m,
              proposals: m.proposals?.map((p) =>
                p.id === propId ? { ...p, status: approve ? "applied" : "dismissed" } : p
              ),
            }
      );
      if (wasPlanApproval) {
        updated.push({
          role: "assistant",
          anchorId: "stage-4-setup-complete",
          text:
            "**Setup complete — your profile and training block are now active.**\n\n" +
            "- **Today**: Check daily readiness gatekeeper status, HR ceiling, and your prescribed session.\n" +
            `- **Activities**: Review synced Garmin ${hyroxEnabled ? "runs/HYROX splits" : "runs"}, .fit telemetry, and Garmin notes.\n` +
            "- **Coach**: Ask questions anytime or run weekly/monthly block reviews from the Tools menu.",
        });
      }
      persistChatHistory(updated);
      return updated;
    });
    if (!approve) {
      setChatInput(`Please revise the proposed ${targetProp.target_file}: `);
      chatInputRef.current?.focus();
    }
    if (wasProfileApproval) {
      requestAnimationFrame(() => {
        document
          .getElementById("stage-3-history-sync-card")
          ?.scrollIntoView({ behavior: "smooth", block: "start" });
      });
    }
    if (wasPlanApproval) {
      setJustCompletedGuidedSetup(true);
      setTimeout(() => setJustCompletedGuidedSetup(false), 2000);
      requestAnimationFrame(() => {
        requestAnimationFrame(() => {
          document
            .getElementById("stage-4-setup-complete")
            ?.scrollIntoView({ behavior: "smooth", block: "start" });
        });
      });
    }
  }

  async function handleApplyCalendarAction(msgIdx: number, propId: string) {
    const targetProp = messages[msgIdx]?.calendar_action_proposals?.find((p) => p.id === propId);
    if (!targetProp) return;
    try {
      const res = await invoke<{
        plan: PlanFile;
        outcomes: CalendarOutcomeEntry[];
        outcomes_updated: boolean;
        readiness_state: ReadinessState;
        today_adapted_target: AuthoritativeTarget;
      }>("apply_calendar_action_proposal", {
        proposalJson: targetProp,
        expectedRevision: targetProp.base_plan_revision ?? null,
      });

      setState((prev) =>
        prev
          ? {
              ...prev,
              readiness_state: res.readiness_state,
            }
          : prev
      );
      setCalendarData((prev) =>
        prev
          ? {
              ...prev,
              plan: res.plan,
              outcomes: res.outcomes,
              today_adapted_target: res.today_adapted_target,
            }
          : prev
      );
      setMessages((prev) => {
        const updated = prev.map((m, i) =>
          i !== msgIdx
            ? m
            : {
                ...m,
                calendar_action_proposals: m.calendar_action_proposals?.map((p) =>
                  p.id === propId ? { ...p, status: "applied" as const, error_message: null } : p
                ),
              }
        );
        persistChatHistory(updated);
        return updated;
      });
      await Promise.all([reload(), refreshCalendarData()]);
    } catch (err) {
      const errMsg = err instanceof Error ? err.message : String(err);
      setMessages((prev) => {
        const updated = prev.map((m, i) =>
          i !== msgIdx
            ? m
            : {
                ...m,
                calendar_action_proposals: m.calendar_action_proposals?.map((p) =>
                  p.id === propId ? { ...p, status: "failed" as const, error_message: errMsg } : p
                ),
              }
        );
        persistChatHistory(updated);
        return updated;
      });
    }
  }

  async function handleDismissCalendarAction(msgIdx: number, propId: string) {
    setMessages((prev) => {
      const updated = prev.map((m, i) =>
        i !== msgIdx
          ? m
          : {
              ...m,
              calendar_action_proposals: m.calendar_action_proposals?.map((p) =>
                p.id === propId ? { ...p, status: "dismissed" as const, error_message: null } : p
              ),
            }
      );
      persistChatHistory(updated);
      return updated;
    });
    void invoke("dismiss_calendar_action_proposal", { proposalId: propId }).catch(() => {
      // Best-effort SQLite dismissal update
    });
  }

  function formatCalendarOpFallback(op: CalendarActionOp): string {
    const title = op.title?.trim() || op.type?.replace(/_/g, " ") || op.session_id || "Session";
    switch (op.action) {
      case "reschedule":
        return `Move: ${title} (${op.date ?? "?"} → ${op.new_date ?? "?"})`;
      case "edit":
        return `Edit: ${title}${op.date ? ` (${op.date})` : ""}`;
      case "skip":
        return `Skip: ${op.date ?? "?"} · ${title}${op.skip_reason ? ` — ${op.skip_reason}` : ""}`;
      case "add":
        return `Add: ${title} (${op.date ?? op.new_date ?? "?"})`;
      case "remove":
        return `Remove: ${title}${op.date ? ` (${op.date})` : ""}`;
      default:
        return `${op.action}: ${title}`;
    }
  }

  const stageSteps: { id: FirstUseStage; label: string }[] = [
    { id: "intake", label: "1. File Intake" },
    { id: "profile_approval", label: "2. Profile Approval" },
    { id: "history_sync", label: "3. History Sync" },
    { id: "plan_approval", label: "4. Plan Approval" },
  ];
  const currentStageIdx = stageSteps.findIndex((s) => s.id === firstUseStage);
  const gearPendingNamingCount = (gearData?.shoes ?? []).filter((s) => s.is_pending_naming).length;
  const gearAlertCount = gearData?.active_alert_count ?? 0;
  const hasGearBadge = gearAlertCount > 0 || gearPendingNamingCount > 0;

  return (
    <div
      className={`app-shell ${tab === "coach" && layoutTier !== "expanded" ? "app-shell-coach-active" : ""}`}
      data-layout={layoutTier}
      data-platform={isMobilePlatform ? "mobile" : "desktop"}
    >
      <aside className="sidebar">
        <h1>1Hz</h1>
        <button className={`nav-btn ${tab === "today" ? "active" : ""}`} onClick={() => setTab("today")}>
          <Sun size={16} />
          <span>Today</span>
          <span className="nav-shortcut">Ctrl+1</span>
        </button>
        <button className={`nav-btn ${tab === "calendar" ? "active" : ""}`} onClick={() => setTab("calendar")}>
          <Calendar size={16} />
          <span>Calendar</span>
          <span className="nav-shortcut">Ctrl+2</span>
        </button>
        <button
          className={`nav-btn ${tab === "activities" ? "active" : ""}`}
          onClick={() => {
            setSelectedActivity(null);
            setTab("activities");
          }}
        >
          <Activity size={16} />
          <span>Activities</span>
          <span className="nav-shortcut">Ctrl+3</span>
        </button>
        <button className={`nav-btn ${tab === "trends" ? "active" : ""}`} onClick={() => setTab("trends")}>
          <TrendingUp size={16} />
          <span>Trends</span>
          <span className="nav-shortcut">Ctrl+4</span>
        </button>
        <button className={`nav-btn ${tab === "sleep" ? "active" : ""}`} onClick={() => setTab("sleep")}>
          <Moon size={16} />
          <span>Sleep</span>
          <span className="nav-shortcut">Ctrl+5</span>
        </button>
        <button className={`nav-btn ${tab === "hrv" ? "active" : ""}`} onClick={() => setTab("hrv")}>
          <HeartPulse size={16} />
          <span>HRV</span>
          <span className="nav-shortcut">Ctrl+6</span>
        </button>
        <button className={`nav-btn ${tab === "records" ? "active" : ""}`} onClick={() => setTab("records")}>
          <Trophy size={16} />
          <span>Records</span>
          <span className="nav-shortcut">Ctrl+7</span>
        </button>
        <button className={`nav-btn ${tab === "explorer" ? "active" : ""}`} onClick={() => setTab("explorer")}>
          <Compass size={16} />
          <span>Explorer</span>
          <span className="nav-shortcut">Ctrl+8</span>
        </button>
        <button className={`nav-btn ${tab === "coach" ? "active" : ""}`} onClick={() => setTab("coach")}>
          <MessageSquare size={16} />
          <span>Coach</span>
          <span className="nav-shortcut">Ctrl+9</span>
        </button>
        <button className={`nav-btn ${tab === "gear" ? "active" : ""}`} onClick={() => setTab("gear")}>
          <span className="nav-icon-wrap">
            <Footprints size={16} />
            {gearPendingNamingCount > 0 && (
              <span className="nav-rail-badge" aria-hidden="true">
                {gearPendingNamingCount}
              </span>
            )}
          </span>
          <span>Gear</span>
          {gearPendingNamingCount > 0 ? (
            <span
              className="nav-pending-badge"
              aria-label={`${gearPendingNamingCount} new gear detected`}
            >
              {gearPendingNamingCount}
            </span>
          ) : (
            <span className="nav-shortcut">Ctrl+0</span>
          )}
        </button>
        <div
          className="sidebar-footer"
          style={{
            marginTop: "auto",
            padding: 8,
            borderTop: "1px solid var(--border)",
            display: "flex",
            flexDirection: "column",
            gap: 6,
          }}
        >
          <button
            className={`nav-btn ${tab === "settings" ? "active" : ""}`}
            onClick={() => setTab("settings")}
          >
            <Settings size={16} />
            <span>Settings</span>
            <span className="nav-shortcut">Ctrl+,</span>
          </button>
          <button
            className="secondary sidebar-sync-btn"
            style={{ width: "100%", display: "flex", alignItems: "center", justifyContent: "center", gap: 6 }}
            disabled={busy || syncWatchBusy || backfillBusy}
            onClick={() => void triggerGarminWatchSync()}
            title="Sync Watch"
          >
            <RefreshCw size={14} className={syncWatchBusy || backfillBusy ? "spin" : undefined} />
            <span>
              {layoutTier === "medium"
                ? syncWatchBusy || backfillBusy
                  ? "Sync…"
                  : "Sync"
                : syncWatchBusy || backfillBusy
                ? "Syncing…"
                : "Sync Watch"}
            </span>
          </button>
          {(syncWatchBusy || backfillBusy) && (
            <div className="sidebar-sync-progress">
              <div className="sidebar-sync-msg">
                {backfillProgress?.message || "Syncing Garmin data…"}
              </div>
              <div className="progress-track">
                <div
                  className={`progress-fill ${
                    backfillProgress?.phase === "saving" || backfillProgress?.phase === "done"
                      ? ""
                      : "indeterminate"
                  }`}
                  style={
                    backfillProgress?.phase === "done"
                      ? { width: "100%" }
                      : backfillProgress?.phase === "saving"
                      ? { width: "90%" }
                      : undefined
                  }
                />
              </div>
            </div>
          )}
        </div>
      </aside>

      {layoutTier === "compact" && tab !== "coach" && (
        <header className="compact-top-bar">
          <div className="compact-top-brand">
            <span>1Hz</span>
            {UTILITY_TAB_SET.has(tab) && (
              <span className="pill accent compact-top-utility-pill">
                {tab === "gear" ? "Gear" : tab === "explorer" ? "Explorer" : "Settings"}
              </span>
            )}
          </div>
          <button
            type="button"
            className={`secondary compact-menu-btn ${UTILITY_TAB_SET.has(tab) ? "active" : ""}`}
            aria-label="Open Utility Menu"
            aria-expanded={showUtilityMenu}
            onClick={() => setShowUtilityMenu((v) => !v)}
          >
            <Menu size={18} />
            {gearPendingNamingCount > 0 ? (
              <span
                className="utility-menu-badge"
                aria-label={`${gearPendingNamingCount} new gear detected`}
              >
                {gearPendingNamingCount}
              </span>
            ) : hasGearBadge ? (
              <span className="utility-menu-dot" aria-hidden="true" />
            ) : null}
          </button>
        </header>
      )}

      <main className={`main ${tab === "coach" && layoutTier !== "expanded" ? "main-coach-shell" : ""}`}>
        {layoutTier === "compact" && INSIGHTS_TAB_SET.has(tab) && (
          <nav className="insights-subnav" role="tablist" aria-label="Insights views">
            {INSIGHTS_TABS.map((item) => (
              <button
                key={item.id}
                ref={tab === item.id ? activeInsightsPillRef : undefined}
                type="button"
                role="tab"
                aria-selected={tab === item.id}
                className={`insights-pill-btn ${tab === item.id ? "active" : ""}`}
                onClick={() => setTab(item.id)}
              >
                {item.label}
              </button>
            ))}
          </nav>
        )}
        {availableUpdate && (
          <div
            style={{
              marginBottom: 14,
              padding: "10px 14px",
              borderRadius: 10,
              border: "1px solid var(--border)",
              background: "var(--card)",
              display: "flex",
              alignItems: "center",
              justifyContent: "space-between",
              gap: 12,
            }}
          >
            <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
              <span className="pill green">Update v{availableUpdate.version} available</span>
              <span className="muted" style={{ fontSize: 13 }}>
                {updateReadyToRestart
                  ? "Ready to restart and finish installing."
                  : "A signed update is ready to install."}
              </span>
            </div>
            {updateReadyToRestart ? (
              <button className="primary" onClick={() => void handleRelaunchApp()}>
                Restart Now
              </button>
            ) : (
              <button className="secondary" onClick={() => setTab("settings")}>
                View Update
              </button>
            )}
          </div>
        )}
        {tab === "today" && (
          <>
            <div className="today-header">
              <div className="today-header-left">
                <h2 className="today-title">Today</h2>
                <span className="today-subtitle">{formatTodayHeading()}</span>
              </div>
              {layoutTier === "compact" && (
                <button
                  type="button"
                  className="secondary compact-sync-btn"
                  disabled={busy || syncWatchBusy || backfillBusy}
                  onClick={() => void triggerGarminWatchSync()}
                  aria-label="Sync Garmin Watch"
                >
                  <RefreshCw size={14} className={syncWatchBusy || backfillBusy ? "spin" : undefined} />
                  <span>{syncWatchBusy || backfillBusy ? "Syncing…" : "Sync"}</span>
                </button>
              )}
            </div>
            {(syncWatchBusy || backfillBusy) && layoutTier === "compact" && (
              <div className="backfill-progress-strip" style={{ marginBottom: 12 }}>
                <div className="muted" style={{ fontSize: 12, marginBottom: 5 }}>
                  {backfillProgress?.message || "Syncing Garmin data…"}
                </div>
                <div className="progress-track">
                  <div
                    className={`progress-fill ${
                      backfillProgress?.phase === "saving" || backfillProgress?.phase === "done"
                        ? ""
                        : "indeterminate"
                    }`}
                    style={
                      backfillProgress?.phase === "done"
                        ? { width: "100%" }
                        : backfillProgress?.phase === "saving"
                        ? { width: "90%" }
                        : undefined
                    }
                  />
                </div>
              </div>
            )}

            {(!state.has_garmin_key || !state.has_gemini_key) && !dismissedMissingKeysBanner && (
              <div
                className="card"
                style={{
                  marginBottom: 14,
                  padding: "12px 14px",
                  display: "flex",
                  alignItems: "center",
                  justifyContent: "space-between",
                  gap: 12,
                  flexWrap: "wrap",
                  border: "1px solid var(--border)",
                }}
              >
                <div style={{ display: "flex", flexDirection: "column", gap: 2 }}>
                  <strong style={{ fontSize: 13.5 }}>
                    {!state.has_garmin_key && !state.has_gemini_key
                      ? "Add your Garmin & Gemini API keys to finish setup"
                      : !state.has_garmin_key
                      ? "Garmin Personal API key not set"
                      : "Gemini API key not set"}
                  </strong>
                  <span className="muted" style={{ fontSize: 12.5 }}>
                    {!state.has_garmin_key && !state.has_gemini_key
                      ? "No Garmin or Gemini keys were found in Google Drive yet. Add them in Settings to sync workouts and enable live AI coaching."
                      : !state.has_garmin_key
                      ? "Add your Garmin Personal API key in Settings to sync activities, sleep, and HRV."
                      : "Add your Gemini API key in Settings for live AI coaching (or use Clipboard Packet mode)."}
                  </span>
                </div>
                <div style={{ display: "flex", gap: 8, alignItems: "center" }}>
                  <button className="primary" onClick={() => setTab("settings")}>
                    Open Settings
                  </button>
                  <button
                    className="secondary"
                    onClick={() => setDismissedMissingKeysBanner(true)}
                  >
                    Dismiss
                  </button>
                </div>
              </div>
            )}

            <div className="today-top-grid">
            <div className="card">
              <div className="card-header">
                <div style={{ display: "flex", alignItems: "center", gap: "6px 10px", flexWrap: "wrap" }}>
                  <strong>Coach Readiness</strong>
                  {r && (
                    <span className="phase-badge">
                      {formatPhaseLabel(r.plan_context.mesocycle_phase)}
                    </span>
                  )}
                  <span
                    className="muted"
                    style={{ display: "inline-flex", alignItems: "center", gap: 6, flexWrap: "wrap" }}
                  >
                    <span>{r ? r.date : "Not computed yet"}</span>
                    {r && <UpdatedStamp iso={r.updated_at} prefix="· " />}
                    {r?.telemetry_provenance?.source && (
                      <span>· {r.telemetry_provenance.source}</span>
                    )}
                  </span>
                </div>
                <div className="readiness-actions">
                  {latestRun && (
                    <button
                      type="button"
                      className="secondary readiness-action-btn"
                      title="Analyze Latest Run"
                      onClick={() => void analyzeInCoach(latestRun)}
                    >
                      <Sparkles size={14} />
                      <span>{layoutTier === "compact" ? "Analyze Run" : "Analyze Latest Run"}</span>
                    </button>
                  )}
                  <button
                    type="button"
                    className="secondary readiness-action-btn"
                    title="Voice Check-In"
                    disabled={busy || voiceRecording || voiceProcessing}
                    onClick={triggerVoiceCheckInFromToday}
                  >
                    <Mic size={14} />
                    <span>{layoutTier === "compact" ? "Voice" : "Voice Check-In"}</span>
                  </button>
                  <button
                    type="button"
                    className="secondary readiness-action-btn"
                    title="Edit Envelope"
                    onClick={() => void openEditEnvelopeModal()}
                  >
                    <SquarePen size={14} />
                    <span>{layoutTier === "compact" ? "Envelope" : "Edit Envelope"}</span>
                  </button>
                  <button
                    type="button"
                    className="secondary readiness-action-btn"
                    title="Recompute"
                    onClick={async () => {
                      await invoke("recompute_readiness");
                      await reload();
                    }}
                  >
                    <span>Recompute</span>
                  </button>
                </div>
              </div>
              {r ? (
                <div>
                  <div style={{ display: "flex", alignItems: "center", gap: 10, flexWrap: "wrap" }}>
                    <span className={`pill ${pillClass}`}>{r.prescription_summary.decision}</span>
                    <span style={{ fontSize: 14 }}>
                      <strong>{r.prescription_summary.distance_km.toFixed(1)} km</strong>
                      {r.prescription_summary.duration_mins > 0
                        ? ` (${r.prescription_summary.duration_mins} min)`
                        : ""}{" "}
                      · HR ceiling <strong>{r.prescription_summary.hr_ceiling_bpm} bpm</strong>
                      {r.prescription_summary.shoe_platform && (
                        <>
                          {" · "}
                          <button
                            type="button"
                            className="readiness-shoe-link"
                            onClick={() => setTab("gear")}
                            title="Open Gear"
                          >
                            <Footprints size={13} aria-hidden="true" />
                            <span>{r.prescription_summary.shoe_platform}</span>
                          </button>
                        </>
                      )}
                    </span>
                  </div>

                  {r.gatekeeper.hard_blocks.length > 0 && (
                    <div className="readiness-callout red">
                      {r.gatekeeper.hard_blocks.map((msg, i) => (
                        <div key={i}>{msg}</div>
                      ))}
                    </div>
                  )}
                  {r.gatekeeper.caution_flags.length > 0 && (
                    <div className="readiness-callout amber">
                      {r.gatekeeper.caution_flags.map((msg, i) => (
                        <div key={i}>{msg}</div>
                      ))}
                    </div>
                  )}

                  {(() => {
                    const usedKm = r.gatekeeper.rolling_7d_km;
                    const remKm = r.gatekeeper.remaining_weekly_budget_km;
                    const maxKm = Math.max(0.1, usedKm + remKm);
                    const pct = Math.min(100, Math.max(0, (usedKm / maxKm) * 100));
                    const barClass =
                      !r.gatekeeper.run_permitted
                        ? "red"
                        : pct >= 85
                        ? "amber"
                        : "";
                    return (
                      <div className="envelope-section">
                        <div className="envelope-top">
                          <strong>Weekly Envelope</strong>
                          <span className="muted">
                            {usedKm.toFixed(1)} / {maxKm.toFixed(1)} km used ({r.gatekeeper.rolling_7d_runs}{" "}
                            {r.gatekeeper.rolling_7d_runs === 1 ? "run" : "runs"}) ·{" "}
                            <strong>{remKm.toFixed(1)} km</strong> left · Today max{" "}
                            <strong>{r.gatekeeper.effective_today_max_km.toFixed(1)} km</strong>
                          </span>
                        </div>
                        <div className="envelope-bar-track">
                          <div
                            className={`envelope-bar-fill ${barClass}`}
                            style={{ width: `${pct.toFixed(1)}%` }}
                          />
                        </div>
                      </div>
                    );
                  })()}
                </div>
              ) : (
                <div className="muted">
                  Click Recompute to evaluate local readiness from your synced history.
                </div>
              )}
            </div>

            <div className={`card briefing-card${briefingVerdict ? ` verdict-${briefingVerdict.tone}` : ""}`}>
              <div className="card-header" style={{ marginBottom: 8 }}>
                <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
                  <strong>Your day</strong>
                  {briefing && (
                    <span className="phase-badge">
                      {shortModelName(briefing.model_id)}
                    </span>
                  )}
                </div>
                <div className="card-header-meta">
                  <UpdatedStamp iso={briefing?.updated_at} />
                  {briefing && <span className="card-disclaimer">Can be wrong</span>}
                  {state.has_gemini_key && (
                    <button
                      className="secondary"
                      style={{ display: "flex", alignItems: "center", gap: 5, fontSize: 12.5, padding: "5px 10px" }}
                      disabled={briefingBusy}
                      onClick={() => void handleRegenerateBriefing()}
                    >
                      <RefreshCw size={13} />
                      {briefingBusy ? "Updating…" : "Regenerate"}
                    </button>
                  )}
                </div>
              </div>
              {briefingVerdict && (
                <div className={`briefing-verdict-strip ${briefingVerdict.tone}`}>
                  <div className="briefing-verdict-top">
                    <span className={`pill ${briefingVerdict.tone} briefing-verdict-pill`}>
                      {briefingVerdict.pillLabel}
                    </span>
                    {briefingVerdict.rxText && (
                      <span className="briefing-verdict-rx">{briefingVerdict.rxText}</span>
                    )}
                  </div>
                  {briefingVerdict.primaryFlag && (
                    <div className={`briefing-verdict-flag ${briefingVerdict.tone}`}>
                      {briefingVerdict.primaryFlag}
                    </div>
                  )}
                </div>
              )}
              {!state.has_gemini_key ? (
                <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: 12, flexWrap: "wrap" }}>
                  <span className="muted">
                    Add a Gemini API key in Settings to generate your personalized morning briefing.
                  </span>
                  <button className="secondary" onClick={() => setTab("settings")}>
                    Open Settings
                  </button>
                </div>
              ) : briefingBusy && !briefing ? (
                <div className="muted">Preparing your morning briefing…</div>
              ) : briefing ? (
                <div>
                  <div className="briefing-headline">{briefing.headline}</div>
                  <div className="briefing-body">
                    {briefing.body
                      .split(/\n{2,}/)
                      .map((p) => p.trim())
                      .filter(Boolean)
                      .map((para, i) => (
                        <p key={i}>{para}</p>
                      ))}
                  </div>
                  {briefing.action_cue.trim() && (
                    <div className="action-cue-box">
                      <div className="action-cue-label">Action cue</div>
                      <div style={{ fontSize: 13.5, fontWeight: 500 }}>{briefing.action_cue}</div>
                    </div>
                  )}
                  {briefingError && (
                    <div className="key-status-err" style={{ marginTop: 8 }}>
                      {briefingError}
                    </div>
                  )}
                </div>
              ) : briefingError ? (
                <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: 10, flexWrap: "wrap" }}>
                  <span className="key-status-err">{briefingError}</span>
                  <button className="secondary" onClick={() => void handleRegenerateBriefing()}>
                    Retry
                  </button>
                </div>
              ) : (
                <div className="muted">No morning briefing generated yet. Click Regenerate to create one.</div>
              )}
            </div>
            </div>

            <div className="biometrics-grid">
              {/* 1. Sleep Card */}
              <div className="bio-card">
                <div className="bio-card-head">
                  <span className="bio-card-label">Sleep</span>
                  {todayDay?.sleep_score != null && (
                    <span
                      className={`pill ${
                        todayDay.sleep_score >= 80
                          ? "green"
                          : todayDay.sleep_score >= 60
                          ? "amber"
                          : "red"
                      }`}
                    >
                      score {todayDay.sleep_score}
                    </span>
                  )}
                </div>
                <div>
                  <div className="bio-card-val">
                    {formatSleepDuration(sleepSeconds)}
                  </div>
                </div>
                {sleepStageTotal > 0 ? (
                  <div>
                    <div className="sleep-stage-bar" aria-label="Sleep stages">
                      {(todayDay?.sleep_deep_sec ?? 0) > 0 && (
                        <div
                          className="sleep-stage-seg"
                          style={{
                            width: `${((todayDay!.sleep_deep_sec! / sleepStageTotal) * 100).toFixed(1)}%`,
                            background: "#6366F1",
                          }}
                          title={`Deep ${formatStageCompact(todayDay?.sleep_deep_sec)}`}
                        />
                      )}
                      {(todayDay?.sleep_light_sec ?? 0) > 0 && (
                        <div
                          className="sleep-stage-seg"
                          style={{
                            width: `${((todayDay!.sleep_light_sec! / sleepStageTotal) * 100).toFixed(1)}%`,
                            background: "#38BDF8",
                          }}
                          title={`Light ${formatStageCompact(todayDay?.sleep_light_sec)}`}
                        />
                      )}
                      {(todayDay?.sleep_rem_sec ?? 0) > 0 && (
                        <div
                          className="sleep-stage-seg"
                          style={{
                            width: `${((todayDay!.sleep_rem_sec! / sleepStageTotal) * 100).toFixed(1)}%`,
                            background: "#A855F7",
                          }}
                          title={`REM ${formatStageCompact(todayDay?.sleep_rem_sec)}`}
                        />
                      )}
                      {(todayDay?.sleep_awake_sec ?? 0) > 0 && (
                        <div
                          className="sleep-stage-seg"
                          style={{
                            width: `${((todayDay!.sleep_awake_sec! / sleepStageTotal) * 100).toFixed(1)}%`,
                            background: "#F472B6",
                          }}
                          title={`Awake ${formatStageCompact(todayDay?.sleep_awake_sec)}`}
                        />
                      )}
                    </div>
                    <div className="sleep-stage-legend" style={{ marginTop: 7 }}>
                      <span>
                        <span className="sleep-dot" style={{ background: "#6366F1" }} />
                        Deep {formatStageCompact(todayDay?.sleep_deep_sec)}
                      </span>
                      <span>
                        <span className="sleep-dot" style={{ background: "#38BDF8" }} />
                        Light {formatStageCompact(todayDay?.sleep_light_sec)}
                      </span>
                      <span>
                        <span className="sleep-dot" style={{ background: "#A855F7" }} />
                        REM {formatStageCompact(todayDay?.sleep_rem_sec)}
                      </span>
                      <span>
                        <span className="sleep-dot" style={{ background: "#F472B6" }} />
                        Awake {formatStageCompact(todayDay?.sleep_awake_sec)}
                      </span>
                    </div>
                  </div>
                ) : (
                  <div className="bio-subtext">Sleep stages appear after morning watch sync.</div>
                )}
                <div className="bio-footer">
                  <span>
                    {sleepStartHhMm && sleepEndHhMm
                      ? `${sleepStartHhMm} – ${sleepEndHhMm}`
                      : "Window unavailable"}
                  </span>
                  {todayDay?.date && <span>{todayDay.date}</span>}
                </div>
              </div>

              {/* 2. HRV Card */}
              <div className="bio-card">
                <div className="bio-card-head">
                  <span className="bio-card-label">HRV</span>
                  {hrvStatusBadge && (
                    <span className={`pill ${hrvStatusBadge.tone}`}>{hrvStatusBadge.label}</span>
                  )}
                </div>
                <div>
                  <div className="bio-card-val">
                    {todayDay?.hrv_last_night ?? "–"}
                    {todayDay?.hrv_last_night != null && <span className="bio-card-unit">ms</span>}
                  </div>
                  <div className="bio-subtext">
                    {hrv7dAvg != null ? `7d avg ${hrv7dAvg} ms` : "No 7d avg"}
                    {todayDay?.hrv_baseline_low != null && todayDay?.hrv_baseline_high != null
                      ? ` · Balanced ${todayDay.hrv_baseline_low}–${todayDay.hrv_baseline_high} ms`
                      : ""}
                  </div>
                </div>
                <SparklineSvg
                  values={hrvSeriesPoints}
                  color="#52B788"
                  bandLow={todayDay?.hrv_baseline_low ?? null}
                  bandHigh={todayDay?.hrv_baseline_high ?? null}
                  unit="ms"
                />
                <div className="bio-footer">
                  <span>Overnight status</span>
                  <span>{hrvSeriesPoints.length > 0 ? `${hrvSeriesPoints.length}d trend` : "No history"}</span>
                </div>
              </div>

              {/* 3. Energy (Body Battery) Card */}
              <div className="bio-card">
                <div className="bio-card-head">
                  <span className="bio-card-label">Energy · Body Battery</span>
                  {todayDay?.body_battery_high != null && (
                    <span className="phase-badge">Peak {todayDay.body_battery_high}</span>
                  )}
                </div>
                <div>
                  <div className="bio-card-val">
                    {todayDay?.body_battery_latest ?? todayDay?.body_battery_high ?? "–"}
                    {(todayDay?.body_battery_latest != null || todayDay?.body_battery_high != null) && (
                      <span className="bio-card-unit">
                        {todayDay?.body_battery_latest != null ? "now" : "high"}
                      </span>
                    )}
                  </div>
                </div>
                <BodyBatteryChartSvg
                  series={todayDay?.body_battery_series ?? null}
                  fallbackLevel={todayDay?.body_battery_latest ?? todayDay?.body_battery_high ?? null}
                />
                <div className="bio-footer">
                  <span>
                    High {todayDay?.body_battery_high ?? "–"} · Low {todayDay?.body_battery_low ?? "–"}
                  </span>
                  <span>
                    +{todayDay?.body_battery_charged ?? "–"} / -{todayDay?.body_battery_drained ?? "–"}
                  </span>
                </div>
              </div>

              {/* 4. Resting Heart Rate Card */}
              <div className="bio-card">
                <div className="bio-card-head">
                  <span className="bio-card-label">Resting Heart Rate</span>
                  {todayDay?.resting_hr != null && effectiveRhrBaseline != null && (
                    <span
                      className={`pill ${
                        todayDay.resting_hr - effectiveRhrBaseline.bpm >= 5
                          ? "red"
                          : todayDay.resting_hr - effectiveRhrBaseline.bpm >= 2
                          ? "amber"
                          : "green"
                      }`}
                    >
                      {todayDay.resting_hr - effectiveRhrBaseline.bpm >= 0 ? "+" : ""}
                      {todayDay.resting_hr - effectiveRhrBaseline.bpm} vs {effectiveRhrBaseline.bpm}
                    </span>
                  )}
                </div>
                <div className="bio-card-val">
                  {todayDay?.resting_hr ?? "–"}
                  {todayDay?.resting_hr != null && <span className="bio-card-unit">bpm</span>}
                </div>
                <SparklineSvg values={rhrSeriesPoints} color="#E06C75" unit="bpm" />
                <div className="bio-footer">
                  <span>
                    {effectiveRhrBaseline != null
                      ? effectiveRhrBaseline.source === "manual_override"
                        ? `Manual baseline ${effectiveRhrBaseline.bpm} bpm`
                        : `30d median ${effectiveRhrBaseline.bpm} bpm`
                      : "30d median –"}
                  </span>
                  <span>{rhrSeriesPoints.length}d curve</span>
                </div>
              </div>

              {/* 5. Stress Card */}
              <div className="bio-card">
                <div className="bio-card-head">
                  <span className="bio-card-label">Stress</span>
                  <span className="phase-badge">{stressDescriptor(todayDay?.stress_avg)}</span>
                </div>
                <div className="bio-card-val">
                  {todayDay?.stress_avg != null ? todayDay.stress_avg : "–"}
                  {todayDay?.stress_avg != null && <span className="bio-card-unit">avg</span>}
                </div>
                <SparklineSvg values={stressSeriesPoints} color="#E9A84C" unit="" />
                <div className="bio-footer">
                  <span>All-day Garmin stress</span>
                  <span>{stressSeriesPoints.length}d curve</span>
                </div>
              </div>

              {/* 6. Steps Card */}
              <div className="bio-card">
                <div className="bio-card-head">
                  <span className="bio-card-label">Steps</span>
                  {todayDay?.step_goal != null && todayDay.step_goal > 0 && (
                    <span className="phase-badge">Goal {todayDay.step_goal.toLocaleString()}</span>
                  )}
                </div>
                <div className="bio-card-val">
                  {todayDay?.steps != null ? todayDay.steps.toLocaleString() : "–"}
                </div>
                <SparklineSvg values={stepsSeriesPoints} color="#38BDF8" unit="steps" />
                <div className="bio-footer">
                  <span>
                    {todayDay?.steps != null && todayDay?.step_goal
                      ? `${Math.min(999, Math.round((todayDay.steps / todayDay.step_goal) * 100))}% of daily goal`
                      : "Daily movement"}
                  </span>
                  <span>{stepsSeriesPoints.length}d curve</span>
                </div>
              </div>
            </div>

            <div className="today-bottom-grid">
            <div className="card">
              <div className="card-header">
                <strong>7-Day Running Volume</strong>
                <span className="muted">
                  {weeklyBars.reduce((s, b) => s + b.km, 0).toFixed(1)} km ·{" "}
                  {weeklyBars.reduce((s, b) => s + b.runs, 0)} runs
                </span>
              </div>
              <WeeklyVolumeChart bars={weeklyBars} />
            </div>

            {state.activities.length > 0 && (
              <div className="card">
                <div className="card-header">
                  <strong>Recent Activities</strong>
                  <button className="secondary" onClick={() => setTab("activities")}>
                    View all
                  </button>
                </div>
                {state.activities.slice(0, 4).map((a) => (
                  <div
                    key={a.garmin_id}
                    className="activity-row"
                    onClick={() => {
                      setTab("activities");
                      void openActivityDetail(a);
                    }}
                  >
                    <div className="activity-row-title">
                      <strong className="activity-row-name">{a.name || a.type_key}</strong>
                      <div className="muted activity-row-sub">
                        {a.start_iso.slice(0, 10)} · {a.type_key.replace(/_/g, " ")}
                      </div>
                    </div>
                    <div className="activity-row-metrics">
                      <div>{(a.distance_m / 1000).toFixed(2)} km</div>
                      <div className="muted">
                        {a.average_hr ? `${Math.round(a.average_hr)} bpm` : formatDuration(a.moving_duration_sec || a.duration_sec)}
                      </div>
                    </div>
                  </div>
                ))}
              </div>
            )}
            </div>

            {envelopeModalOpen && (
              <div className="modal-backdrop" onClick={() => !envelopeBusy && setEnvelopeModalOpen(false)}>
                <div className="modal-sheet" onClick={(e) => e.stopPropagation()}>
                  <div className="card-header" style={{ marginBottom: 10 }}>
                    <div>
                      <h3 style={{ margin: 0 }}>Edit Training Envelope</h3>
                      <div className="muted" style={{ fontSize: 12 }}>
                        Updates `plan.json` guardrails and immediately recomputes Coach Readiness.
                      </div>
                    </div>
                  </div>

                  <div style={{ marginBottom: 10 }}>
                    <label className="muted" style={{ fontSize: 12 }}>Mesocycle Phase</label>
                    <div className="phase-preset-row">
                      {[
                        "aerobic_reentry",
                        "sesamoid_return_reentry",
                        "aerobic_base_build",
                        "build",
                        "recovery",
                        "taper",
                      ].map((preset) => (
                        <button
                          key={preset}
                          type="button"
                          className={`phase-preset-chip ${envPhase === preset ? "active" : ""}`}
                          onClick={() => setEnvPhase(preset)}
                        >
                          {preset.replace(/_/g, " ")}
                        </button>
                      ))}
                    </div>
                    <input
                      value={envPhase}
                      onChange={(e) => setEnvPhase(e.target.value)}
                      placeholder="aerobic_reentry"
                    />
                  </div>

                  <div className="form-row">
                    <div>
                      <label className="muted" style={{ fontSize: 12 }}>Weekly Distance Cap (km)</label>
                      <input
                        type="number"
                        step="0.5"
                        min="1"
                        value={envMaxWeeklyKm}
                        onChange={(e) => setEnvMaxWeeklyKm(e.target.value)}
                      />
                    </div>
                    <div>
                      <label className="muted" style={{ fontSize: 12 }}>Max Single Run (km)</label>
                      <input
                        type="number"
                        step="0.5"
                        min="0.5"
                        value={envMaxSingleKm}
                        onChange={(e) => setEnvMaxSingleKm(e.target.value)}
                      />
                    </div>
                  </div>

                  <div className="form-row">
                    <div>
                      <label className="muted" style={{ fontSize: 12 }}>Min Rest Between Runs (hrs)</label>
                      <input
                        type="number"
                        step="1"
                        min="0"
                        value={envMinHours}
                        onChange={(e) => setEnvMinHours(e.target.value)}
                      />
                    </div>
                    <div>
                      <label className="muted" style={{ fontSize: 12 }}>Walk HR Cap (bpm)</label>
                      <input
                        type="number"
                        min="60"
                        max="200"
                        value={envWalkHrCap}
                        onChange={(e) => setEnvWalkHrCap(e.target.value)}
                      />
                    </div>
                  </div>

                  <div style={{ marginBottom: 12 }}>
                    <label className="muted" style={{ fontSize: 12 }}>Easy / Session HR Ceiling (bpm)</label>
                    <input
                      type="number"
                      min="80"
                      max="220"
                      value={envSessionHrCap}
                      onChange={(e) => setEnvSessionHrCap(e.target.value)}
                    />
                  </div>

                  {envelopeError && (
                    <div className="key-status-err" style={{ marginBottom: 10 }}>
                      {envelopeError}
                    </div>
                  )}

                  <div style={{ display: "flex", justifyContent: "flex-end", gap: 8 }}>
                    <button
                      type="button"
                      className="secondary"
                      disabled={envelopeBusy}
                      onClick={() => setEnvelopeModalOpen(false)}
                    >
                      Cancel
                    </button>
                    <button
                      type="button"
                      className="primary"
                      disabled={envelopeBusy}
                      onClick={() => void saveEnvelopeEdits()}
                    >
                      {envelopeBusy ? "Saving…" : "Save & Recompute"}
                    </button>
                  </div>
                </div>
              </div>
            )}
          </>
        )}

        {tab === "activities" && !selectedActivity && (() => {
          const globalTotal = state.total_activities_count ?? state.activities.length;
          const isFiltered = Boolean(debouncedActivitiesSearch) || activitiesSportFilter !== "all";
          const displayCount = isFiltered
            ? `${activitiesTotalCount.toLocaleString()} / ${globalTotal.toLocaleString()}`
            : (activitiesTotalCount || globalTotal).toLocaleString();
          const shownRows =
            activitiesList.length > 0 || isFiltered || !activitiesLoading
              ? activitiesList
              : state.activities;
          const knownTotal = isFiltered ? activitiesTotalCount : (activitiesTotalCount || globalTotal);

          return (
            <div className="card">
              <div className="card-header" style={{ marginBottom: 10 }}>
                <h3 style={{ margin: 0 }}>Activities ({displayCount})</h3>
                {layoutTier === "compact" && (
                  <button
                    type="button"
                    className="secondary compact-sync-btn"
                    disabled={busy || syncWatchBusy || backfillBusy}
                    onClick={() => void triggerGarminWatchSync()}
                    aria-label="Sync Garmin Watch"
                  >
                    <RefreshCw size={14} className={syncWatchBusy || backfillBusy ? "spin" : undefined} />
                    <span>{syncWatchBusy || backfillBusy ? "Syncing…" : "Sync"}</span>
                  </button>
                )}
              </div>

              <div className="activities-toolbar">
                <div className="activities-search-wrap">
                  <Search size={15} className="activities-search-icon" />
                  <input
                    type="search"
                    className="activities-search-input"
                    placeholder="Search activities, notes, or date (YYYY-MM)…"
                    value={activitiesSearch}
                    onChange={(e) => setActivitiesSearch(e.target.value)}
                    aria-label="Search activities"
                  />
                  {activitiesSearch && (
                    <button
                      type="button"
                      className="activities-search-clear"
                      aria-label="Clear search"
                      onClick={() => setActivitiesSearch("")}
                    >
                      <X size={14} />
                    </button>
                  )}
                </div>
                <div className="activities-sport-pills" role="tablist" aria-label="Filter activities by sport">
                  {ACTIVITY_SPORT_FILTERS.map((opt) => (
                    <button
                      key={opt.id}
                      type="button"
                      role="tab"
                      aria-selected={activitiesSportFilter === opt.id}
                      className={`activities-sport-pill ${activitiesSportFilter === opt.id ? "active" : ""}`}
                      onClick={() => setActivitiesSportFilter(opt.id)}
                    >
                      {opt.label}
                    </button>
                  ))}
                </div>
              </div>

              {(syncWatchBusy || backfillBusy) && layoutTier === "compact" && (
                <div className="backfill-progress-strip" style={{ marginBottom: 10 }}>
                  <div className="muted" style={{ fontSize: 12, marginBottom: 5 }}>
                    {backfillProgress?.message || "Syncing Garmin data…"}
                  </div>
                  <div className="progress-track">
                    <div
                      className={`progress-fill ${
                        backfillProgress?.phase === "saving" || backfillProgress?.phase === "done"
                          ? ""
                          : "indeterminate"
                      }`}
                      style={
                        backfillProgress?.phase === "done"
                          ? { width: "100%" }
                          : backfillProgress?.phase === "saving"
                          ? { width: "90%" }
                          : undefined
                      }
                    />
                  </div>
                </div>
              )}

              {loadingDetail && <div className="muted">Loading .fit track…</div>}
              {activitiesLoading && shownRows.length === 0 ? (
                <div className="muted" style={{ padding: "12px 0" }}>Loading activities…</div>
              ) : shownRows.length === 0 ? (
                <div className="muted" style={{ padding: "12px 0" }}>
                  {isFiltered ? "No activities match your search or sport filter." : "No activities synced yet."}
                </div>
              ) : (
                <>
                  {shownRows.map((a) => (
                    <div
                      key={a.garmin_id}
                      className="activity-row"
                      onClick={() => void openActivityDetail(a)}
                    >
                      <div className="activity-row-title">
                        <strong className="activity-row-name">{a.name || a.type_key}</strong>
                        <div className="muted activity-row-sub">
                          {a.start_iso.slice(0, 10)} · {a.type_key}
                          {a.garmin_notes ? " · Notes" : ""}
                        </div>
                      </div>
                      <div className="activity-row-metrics">
                        <div>
                          {classifySportFamily(a.type_key) === "swimming"
                            ? `${Math.round(a.distance_m)} m`
                            : a.distance_m > 50
                              ? `${(a.distance_m / 1000).toFixed(2)} km`
                              : formatDuration(a.moving_duration_sec || a.duration_sec)}
                        </div>
                        <div className="muted">{a.average_hr ? `${Math.round(a.average_hr)} bpm` : "–"}</div>
                      </div>
                    </div>
                  ))}
                  <div ref={activitiesSentinelRef} style={{ height: 1 }} />
                  {activitiesHasMore && (
                    <div className="activities-load-more">
                      <span className="muted" style={{ fontSize: 12.5 }}>
                        Showing {shownRows.length.toLocaleString()} of {knownTotal.toLocaleString()}
                      </span>
                      <button
                        type="button"
                        className="secondary"
                        disabled={activitiesLoadingMore}
                        onClick={() => void loadActivitiesPage(shownRows.length, true)}
                      >
                        {activitiesLoadingMore ? "Loading…" : "Load More"}
                      </button>
                    </div>
                  )}
                </>
              )}
            </div>
          );
        })()}

        {tab === "activities" && selectedActivity && (
          <ActivityDetailView
            detail={selectedActivity}
            hyroxEnabled={hyroxEnabled}
            hasGeminiKey={state.has_gemini_key}
            vt1Bpm={
              state.user_profile?.runner_config.vt1_bpm ??
              selectedActivity.track?.audit.easy_hr_ceiling_bpm ??
              state.readiness_state?.prescription_summary.hr_ceiling_bpm ??
              null
            }
            swimHrOffsetBpm={
              state.athlete_config.availability.crossTrainingProfile?.find(
                (s) => s.modality === "swimming"
              )?.hrOffsetBpm ?? null
            }
            onBack={() => {
              setSelectedActivity(null);
              if (detailReturnTab !== "activities") {
                setTab(detailReturnTab);
              }
            }}
            onAnalyze={() => void analyzeInCoach(selectedActivity.activity)}
            reloadingFit={reloadingFit}
            onRefreshFit={async () => {
              if (reloadingFit) return;
              setReloadingFit(true);
              try {
                const refreshed = await invoke<ActivityDetailPayload>("get_activity_detail", {
                  activityId: selectedActivity.activity.garmin_id,
                  forceRefresh: true,
                });
                setSelectedActivity(refreshed);
              } finally {
                setReloadingFit(false);
              }
            }}
            onToggleHyrox={async (isHyrox: boolean) => {
              const updated = await invoke<ActivityDetailPayload>("reclassify_activity_as_hyrox", {
                activityId: selectedActivity.activity.garmin_id,
                isHyrox,
              });
              setSelectedActivity(updated);
              setAnalyticsData(null);
              setRecordsData(null);
              await reload();
            }}
            onActivityUpdated={async (updatedActivity: ActivityRecord) => {
              setSelectedActivity((prev) =>
                prev && prev.activity.garmin_id === updatedActivity.garmin_id
                  ? { ...prev, activity: updatedActivity }
                  : prev
              );
              setAnalyticsData(null);
              await reload();
            }}
          />
        )}

        {tab === "calendar" && (
          <ErrorBoundary>
            <CalendarView
              data={calendarData}
              loading={calendarLoading}
              error={calendarError}
              hasIntervalsKey={Boolean(state.has_intervals_api_key)}
              onOpenSettings={() => setTab("settings")}
              onRefresh={refreshCalendarData}
              onOpenActivity={(id) => void openActivityById(id, "calendar")}
              onAnalyzeActivity={(act) => void analyzeInCoach(act)}
              onAskCoachSwap={(session) => void handleAskCoachSwapSession(session)}
              onOpenGear={() => setTab("gear")}
              onPlanMutated={async () => {
                await refreshCalendarData();
                await reload();
              }}
            />
          </ErrorBoundary>
        )}

        {tab === "trends" && (
          <ErrorBoundary>
            <TrendsView
              activities={analyticsData?.activities ?? state.activities}
              days={analyticsData?.days ?? state.days}
              loading={analyticsLoading}
              onOpenActivity={(id) => void openActivityById(id, "trends")}
            />
          </ErrorBoundary>
        )}

        {tab === "sleep" && (
          <ErrorBoundary>
            <SleepView
              days={analyticsData?.days ?? state.days}
              hasGeminiKey={state.has_gemini_key}
              loading={analyticsLoading}
              cachedTake={sleepTake}
              onTakeUpdated={(take) => setSleepTake(take)}
            />
          </ErrorBoundary>
        )}

        {tab === "hrv" && (
          <ErrorBoundary>
            <HRVView
              days={analyticsData?.days ?? state.days}
              activities={analyticsData?.activities ?? state.activities}
              hasGarminKey={state.has_garmin_key}
              hasGeminiKey={state.has_gemini_key}
              loading={analyticsLoading}
              cachedTake={hrvTake}
              onTakeUpdated={(take) => setHrvTake(take)}
            />
          </ErrorBoundary>
        )}

        {tab === "records" && (
          <ErrorBoundary>
            <RecordsView
              records={recordsData}
              loading={recordsLoading}
              error={recordsError}
              progress={recordsProgress}
              statusMessage={recordsStatusMsg}
              warningMessage={recordsWarning}
              hyroxEnabled={hyroxEnabled}
              onRefresh={() => void refreshRecordsSummary()}
              onOpenActivity={(id) => void openActivityById(id, "records")}
              hasGarminKey={state.has_garmin_key}
              lifetimeBackfillCompleted={state.lifetime_backfill_completed ?? false}
              backfillBusy={backfillBusy}
              onBackfillHistory={() => void handleFullHistoryBackfill()}
            />
          </ErrorBoundary>
        )}

        {tab === "explorer" && (
          <ErrorBoundary>
            <ExplorerView
              summary={explorerData}
              sportFilter={explorerFilter}
              onChangeSportFilter={(next) => {
                setExplorerFilter(next);
              }}
              loading={explorerLoading}
              error={explorerError}
              onRefresh={() => void refreshExplorerSummary()}
              hasGarminKey={state.has_garmin_key}
              lifetimeBackfillCompleted={state.lifetime_backfill_completed ?? false}
              backfillBusy={backfillBusy}
              backfillProgress={backfillProgress}
              onBackfillHistory={() => void handleFullHistoryBackfill()}
            />
          </ErrorBoundary>
        )}

        {tab === "gear" && (
          <ErrorBoundary>
            <GearView
              snapshot={gearData}
              activities={analyticsData?.activities ?? state.activities}
              loading={gearLoading}
              error={gearError}
              onUpdateGear={async (args) => {
                const updated = await invoke<GearForensicsSnapshot>("update_gear_item", {
                  id: args.id,
                  name: args.name ?? null,
                  status: args.status ?? null,
                  initialKm: args.initial_km ?? null,
                  retirementThresholdKm: args.retirement_threshold_km ?? null,
                  gateReason: args.gate_reason ?? null,
                });
                setGearData(updated);
                await reload();
              }}
              onNamePendingGear={async (args) => {
                const updated = await invoke<GearForensicsSnapshot>("name_pending_gear_item", {
                  uuid: args.uuid,
                  name: args.name,
                  status: args.status,
                  initialKm: args.initial_km ?? null,
                  retirementThresholdKm: args.retirement_threshold_km ?? null,
                  gateReason: args.gate_reason ?? null,
                });
                setGearData(updated);
                await reload();
              }}
              onOpenRecords={() => setTab("records")}
            />
          </ErrorBoundary>
        )}

        {tab === "coach" && (
          <div className={`card coach-shell ${layoutTier !== "expanded" ? "coach-shell-adaptive" : ""}`}>
            {layoutTier === "expanded" ? (
              <div className="card-header">
                <div style={{ display: "flex", alignItems: "center", gap: 10, flexWrap: "wrap", minWidth: 0 }}>
                  <strong className="header-nowrap">Living Coach</strong>
                  <span className="pill green header-nowrap">
                    {state.engine_mode === "gemini_api" ? "Gemini API" : "Clipboard Packet"}
                  </span>

                  <div className="model-pill-wrap">
                    <button
                      type="button"
                      className="model-pill-btn header-nowrap"
                      onClick={() => {
                        setShowToolsMenu(false);
                        setShowModelPopover((v) => !v);
                      }}
                    >
                      <span>{coachPillText}</span>
                      <ChevronDown size={13} />
                    </button>
                    {showModelPopover && (
                      <div className="model-popover">
                        <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center", marginBottom: 8 }}>
                          <strong style={{ fontSize: 13 }}>Coach Tab Model</strong>
                          {hasCoachOverride && (
                            <button
                              type="button"
                              className="secondary"
                              style={{ padding: "3px 8px", fontSize: 11 }}
                              onClick={async () => {
                                await invoke("save_coach_model_override", {
                                  modelId: null,
                                  thinkingLevel: null,
                                });
                                await reload();
                                setShowModelPopover(false);
                              }}
                            >
                              Follow Global
                            </button>
                          )}
                        </div>
                        <label className="muted" style={{ fontSize: 12 }}>Model</label>
                        <select
                          style={{ marginTop: 4, marginBottom: 8 }}
                          value={modelSettings.coach_model_override_id ?? "__global__"}
                          onChange={async (e) => {
                            const val = e.target.value;
                            await invoke("save_coach_model_override", {
                              modelId: val === "__global__" ? null : val,
                              thinkingLevel: modelSettings.coach_thinking_override,
                            });
                            await reload();
                          }}
                        >
                          <option value="__global__">
                            Follow Global ({shortModelName(modelSettings.global_model_id)})
                          </option>
                          {GEMINI_MODEL_OPTIONS.map((opt) => (
                            <option key={opt.id} value={opt.id}>
                              {opt.label}
                            </option>
                          ))}
                        </select>
                        <label className="muted" style={{ fontSize: 12 }}>Thinking Level</label>
                        <select
                          style={{ marginTop: 4, marginBottom: 8 }}
                          value={modelSettings.coach_thinking_override ?? "__global__"}
                          onChange={async (e) => {
                            const val = e.target.value;
                            await invoke("save_coach_model_override", {
                              modelId: modelSettings.coach_model_override_id,
                              thinkingLevel: val === "__global__" ? null : val,
                            });
                            await reload();
                          }}
                        >
                          <option value="__global__">
                            Follow Global ({thinkingLabel(modelSettings.global_thinking_level)})
                          </option>
                          <option value="LOW">Low</option>
                          <option value="MEDIUM">Medium</option>
                          <option value="HIGH">High</option>
                        </select>
                        <div style={{ display: "flex", justifyContent: "flex-end" }}>
                          <button
                            type="button"
                            className="primary"
                            style={{ padding: "5px 10px", fontSize: 12 }}
                            onClick={() => setShowModelPopover(false)}
                          >
                            Done
                          </button>
                        </div>
                      </div>
                    )}
                  </div>

                  {ledgerNotice && <span className="pill">{ledgerNotice}</span>}
                </div>
                <div style={{ display: "flex", gap: 8, alignItems: "center", flexWrap: "wrap" }}>
                  <button
                    type="button"
                    className="secondary header-nowrap"
                    style={{ display: "flex", alignItems: "center", gap: 6 }}
                    disabled={busy || messages.length === 0}
                    onClick={() => {
                      clearChatHistoryAll();
                    }}
                  >
                    <SquarePen size={14} /> New Chat
                  </button>
                  {lastTurnPromptTokens > 0 && (() => {
                    const isLongThread = lastTurnPromptTokens >= 45_000;
                    const formattedPrompt = formatCompactTokenCount(lastTurnPromptTokens);
                    const cachedPct = Math.round((lastTurnCachedTokens / lastTurnPromptTokens) * 100);
                    const pillLabel =
                      lastTurnCachedTokens > 0
                        ? `${formattedPrompt} tok · ${cachedPct}% cached`
                        : `${formattedPrompt} tok`;
                    const tooltip = isLongThread
                      ? `Prompt context reached ${lastTurnPromptTokens} tokens (thread total ${threadPromptTokens}). Consider starting a New Chat to keep latency and token cost low.`
                      : `Last turn: ${lastTurnPromptTokens} prompt tokens (${lastTurnCachedTokens} cached) · Thread total: ${threadPromptTokens} tokens`;
                    return (
                      <span
                        className={`pill ${isLongThread ? "amber" : ""}`}
                        style={
                          isLongThread
                            ? { fontFamily: "monospace", whiteSpace: "nowrap" }
                            : {
                                background: "rgba(148, 163, 184, 0.14)",
                                color: "var(--muted)",
                                fontFamily: "monospace",
                                whiteSpace: "nowrap",
                              }
                        }
                        title={tooltip}
                      >
                        {isLongThread && <AlertTriangle size={12} />}
                        {pillLabel}
                      </span>
                    );
                  })()}
                  <button
                    type="button"
                    className="secondary header-nowrap"
                    style={{ display: "flex", alignItems: "center", gap: 6 }}
                    onClick={handleCopyPacket}
                  >
                    {copiedPacket ? <Check size={14} /> : <Clipboard size={14} />}
                    {copiedPacket ? "Copied" : "Copy Coach Packet"}
                  </button>
                  <div className="tools-menu-wrap">
                    <button
                      type="button"
                      className="secondary header-nowrap"
                      aria-label="Coach Tools"
                      style={{ display: "flex", alignItems: "center", gap: 5 }}
                      onClick={() => {
                        setShowModelPopover(false);
                        setShowToolsMenu((v) => !v);
                      }}
                    >
                      <MoreHorizontal size={14} /> Tools
                    </button>
                    {showToolsMenu && (
                      <div className="tools-popover">
                        <button
                          type="button"
                          className="secondary"
                          disabled={busy}
                          onClick={() => {
                            setShowToolsMenu(false);
                            void sendPrompt(
                              "Run a weekly training block review across my last 7 days: mileage, readiness compliance, aerobic decoupling, shoe rotation, and recommended adjustments.",
                              { planningMode: true }
                            );
                          }}
                        >
                          <Sparkles size={13} style={{ marginRight: 6 }} /> Weekly Review
                        </button>
                        <button
                          type="button"
                          className="secondary"
                          disabled={busy}
                          onClick={() => {
                            setShowToolsMenu(false);
                            void sendPrompt(
                              "Run a monthly training block audit across my trailing 28–30 days: volume progression, VT1 ceiling adherence, fatigue trends, and next mesocycle recommendations.",
                              { planningMode: true }
                            );
                          }}
                        >
                          <Sparkles size={13} style={{ marginRight: 6 }} /> Monthly Review
                        </button>
                        <button
                          type="button"
                          className="secondary"
                          onClick={async () => {
                            setShowToolsMenu(false);
                            const selected = await open({
                              multiple: false,
                              filters: [{ name: "Training Ledger", extensions: ["txt", "md"] }],
                            });
                            if (typeof selected === "string" && selected) {
                              try {
                                const lines = await invoke<number>("import_training_ledger", { sourcePath: selected });
                                setLedgerNotice(`Imported ledger (${lines} lines)`);
                              } catch (err) {
                                setLedgerNotice(`Import error: ${err instanceof Error ? err.message : String(err)}`);
                              }
                            }
                          }}
                        >
                          <Upload size={13} style={{ marginRight: 6 }} /> Import Ledger
                        </button>
                        <button
                          type="button"
                          className="secondary"
                          onClick={async () => {
                            setShowToolsMenu(false);
                            const target = await save({
                              defaultPath: "ASPI_Training_Log.txt",
                              filters: [{ name: "Training Ledger", extensions: ["txt", "md"] }],
                            });
                            if (target) {
                              try {
                                const lines = await invoke<number>("export_training_ledger", { targetPath: target });
                                setLedgerNotice(`Exported ledger (${lines} lines)`);
                              } catch (err) {
                                setLedgerNotice(`Export error: ${err instanceof Error ? err.message : String(err)}`);
                              }
                            }
                          }}
                        >
                          <Download size={13} style={{ marginRight: 6 }} /> Export Ledger
                        </button>
                      </div>
                    )}
                  </div>
                </div>
              </div>
            ) : (
              <div className="coach-compact-header">
                <div className="coach-compact-header-inner">
                  <div className="model-pill-wrap">
                    <button
                      type="button"
                      className="model-pill-btn header-nowrap"
                      onClick={() => {
                        setShowToolsMenu(false);
                        setShowModelPopover((v) => !v);
                      }}
                    >
                      <span>
                        {shortModelName(effectiveCoachModelId)} {thinkingShortLabel(effectiveCoachThinking)}
                      </span>
                      <ChevronDown size={13} />
                    </button>
                    {showModelPopover && (
                      <div className="model-popover">
                        <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center", marginBottom: 8 }}>
                          <strong style={{ fontSize: 13 }}>Coach Tab Model</strong>
                          {hasCoachOverride && (
                            <button
                              type="button"
                              className="secondary"
                              style={{ padding: "3px 8px", fontSize: 11 }}
                              onClick={async () => {
                                await invoke("save_coach_model_override", {
                                  modelId: null,
                                  thinkingLevel: null,
                                });
                                await reload();
                                setShowModelPopover(false);
                              }}
                            >
                              Follow Global
                            </button>
                          )}
                        </div>
                        <label className="muted" style={{ fontSize: 12 }}>Model</label>
                        <select
                          style={{ marginTop: 4, marginBottom: 8 }}
                          value={modelSettings.coach_model_override_id ?? "__global__"}
                          onChange={async (e) => {
                            const val = e.target.value;
                            await invoke("save_coach_model_override", {
                              modelId: val === "__global__" ? null : val,
                              thinkingLevel: modelSettings.coach_thinking_override,
                            });
                            await reload();
                          }}
                        >
                          <option value="__global__">
                            Follow Global ({shortModelName(modelSettings.global_model_id)})
                          </option>
                          {GEMINI_MODEL_OPTIONS.map((opt) => (
                            <option key={opt.id} value={opt.id}>
                              {opt.label}
                            </option>
                          ))}
                        </select>
                        <label className="muted" style={{ fontSize: 12 }}>Thinking Level</label>
                        <select
                          style={{ marginTop: 4, marginBottom: 8 }}
                          value={modelSettings.coach_thinking_override ?? "__global__"}
                          onChange={async (e) => {
                            const val = e.target.value;
                            await invoke("save_coach_model_override", {
                              modelId: modelSettings.coach_model_override_id,
                              thinkingLevel: val === "__global__" ? null : val,
                            });
                            await reload();
                          }}
                        >
                          <option value="__global__">
                            Follow Global ({thinkingLabel(modelSettings.global_thinking_level)})
                          </option>
                          <option value="LOW">Low</option>
                          <option value="MEDIUM">Medium</option>
                          <option value="HIGH">High</option>
                        </select>
                        <div style={{ display: "flex", justifyContent: "flex-end" }}>
                          <button
                            type="button"
                            className="primary"
                            style={{ padding: "5px 10px", fontSize: 12 }}
                            onClick={() => setShowModelPopover(false)}
                          >
                            Done
                          </button>
                        </div>
                      </div>
                    )}
                  </div>

                  <div className="coach-header-actions">
                    <button
                      type="button"
                      className="secondary coach-icon-btn"
                      aria-label="New Chat"
                      title="New Chat"
                      disabled={busy || messages.length === 0}
                      onClick={() => {
                        clearChatHistoryAll();
                      }}
                    >
                      <SquarePen size={16} />
                    </button>
                    <div className="tools-menu-wrap">
                      <button
                        type="button"
                        className="secondary coach-icon-btn"
                        aria-label="Coach Menu"
                        title="Coach Menu"
                        onClick={() => {
                          setShowModelPopover(false);
                          setShowToolsMenu((v) => !v);
                        }}
                      >
                        <MoreHorizontal size={17} />
                      </button>
                      {showToolsMenu && (
                        <div className="tools-popover">
                          <button
                            type="button"
                            className="secondary"
                            onClick={() => {
                              setShowToolsMenu(false);
                              void handleCopyPacket();
                            }}
                          >
                            {copiedPacket ? (
                              <Check size={13} style={{ marginRight: 6 }} />
                            ) : (
                              <Clipboard size={13} style={{ marginRight: 6 }} />
                            )}
                            {copiedPacket ? "Copied Packet" : "Copy Coach Packet"}
                          </button>
                          <button
                            type="button"
                            className="secondary"
                            disabled={busy}
                            onClick={() => {
                              setShowToolsMenu(false);
                              void sendPrompt(
                                "Run a weekly training block review across my last 7 days: mileage, readiness compliance, aerobic decoupling, shoe rotation, and recommended adjustments.",
                                { planningMode: true }
                              );
                            }}
                          >
                            <Sparkles size={13} style={{ marginRight: 6 }} /> Weekly Review
                          </button>
                          <button
                            type="button"
                            className="secondary"
                            disabled={busy}
                            onClick={() => {
                              setShowToolsMenu(false);
                              void sendPrompt(
                                "Run a monthly training block audit across my trailing 28–30 days: volume progression, VT1 ceiling adherence, fatigue trends, and next mesocycle recommendations.",
                                { planningMode: true }
                              );
                            }}
                          >
                            <Sparkles size={13} style={{ marginRight: 6 }} /> Monthly Review
                          </button>
                          <button
                            type="button"
                            className="secondary"
                            disabled={busy}
                            onClick={() => {
                              setShowToolsMenu(false);
                              void handleStage1UploadFiles();
                            }}
                          >
                            <Paperclip size={13} style={{ marginRight: 6 }} /> Attach File…
                            {firstUseState.queued_intake_files.length > 0
                              ? ` (${firstUseState.queued_intake_files.length})`
                              : ""}
                          </button>
                          <button
                            type="button"
                            className="secondary"
                            onClick={async () => {
                              setShowToolsMenu(false);
                              const selected = await open({
                                multiple: false,
                                filters: [{ name: "Training Ledger", extensions: ["txt", "md"] }],
                              });
                              if (typeof selected === "string" && selected) {
                                try {
                                  const lines = await invoke<number>("import_training_ledger", { sourcePath: selected });
                                  setLedgerNotice(`Imported ledger (${lines} lines)`);
                                } catch (err) {
                                  setLedgerNotice(`Import error: ${err instanceof Error ? err.message : String(err)}`);
                                }
                              }
                            }}
                          >
                            <Upload size={13} style={{ marginRight: 6 }} /> Import Ledger
                          </button>
                          <button
                            type="button"
                            className="secondary"
                            onClick={async () => {
                              setShowToolsMenu(false);
                              const target = await save({
                                defaultPath: "ASPI_Training_Log.txt",
                                filters: [{ name: "Training Ledger", extensions: ["txt", "md"] }],
                              });
                              if (target) {
                                try {
                                  const lines = await invoke<number>("export_training_ledger", { targetPath: target });
                                  setLedgerNotice(`Exported ledger (${lines} lines)`);
                                } catch (err) {
                                  setLedgerNotice(`Export error: ${err instanceof Error ? err.message : String(err)}`);
                                }
                              }
                            }}
                          >
                            <Download size={13} style={{ marginRight: 6 }} /> Export Ledger
                          </button>
                          <div className="tools-popover-usage">
                            {lastTurnPromptTokens > 0 ? (
                              <>
                                <span
                                  style={
                                    lastTurnPromptTokens >= 45_000
                                      ? { color: "var(--amber)", fontWeight: 600 }
                                      : undefined
                                  }
                                >
                                  {formatCompactTokenCount(lastTurnPromptTokens)} tok
                                  {lastTurnCachedTokens > 0
                                    ? ` · ${Math.round((lastTurnCachedTokens / lastTurnPromptTokens) * 100)}% cached`
                                    : ""}
                                </span>
                                <span className="muted">
                                  Thread: {formatCompactTokenCount(threadPromptTokens)} tok
                                </span>
                              </>
                            ) : (
                              <span className="muted">
                                {state.engine_mode === "gemini_api"
                                  ? "Gemini API · No tokens used yet"
                                  : "Clipboard Packet Mode"}
                              </span>
                            )}
                          </div>
                        </div>
                      )}
                    </div>
                    {layoutTier === "compact" && (
                      <button
                        type="button"
                        className={`secondary coach-icon-btn compact-menu-btn ${UTILITY_TAB_SET.has(tab) ? "active" : ""}`}
                        aria-label="Open Utility Menu"
                        aria-expanded={showUtilityMenu}
                        title="More (Gear, Explorer, Settings)"
                        onClick={() => {
                          setShowModelPopover(false);
                          setShowToolsMenu(false);
                          setShowUtilityMenu((v) => !v);
                        }}
                      >
                        <Menu size={17} />
                        {gearPendingNamingCount > 0 ? (
                          <span
                            className="utility-menu-badge"
                            aria-label={`${gearPendingNamingCount} new gear detected`}
                          >
                            {gearPendingNamingCount}
                          </span>
                        ) : hasGearBadge ? (
                          <span className="utility-menu-dot" aria-hidden="true" />
                        ) : null}
                      </button>
                    )}
                  </div>
                </div>
              </div>
            )}

            <div className="coach-transcript">
              <div className="coach-transcript-inner">
                {layoutTier !== "expanded" && ledgerNotice && (
                  <div className="pill" style={{ marginBottom: 10 }}>
                    {ledgerNotice}
                  </div>
                )}

                {justCompletedGuidedSetup && !isGuidedFirstUse && (
                  <div
                    className="pill green"
                    style={{ marginBottom: 12, display: "inline-flex", alignItems: "center", gap: 6 }}
                  >
                    <Check size={13} /> Setup Complete ✓
                  </div>
                )}

                {isGuidedFirstUse && (
                  <div style={{ marginBottom: 14 }}>
                    <div className="stage-stepper">
                      {stageSteps.map((s, idx) => (
                        <div
                          key={s.id}
                          className={`stage-step ${
                            idx === currentStageIdx ? "active" : idx < currentStageIdx ? "done" : ""
                          }`}
                        >
                          {s.label}
                        </div>
                      ))}
                    </div>

                    {firstUseStage === "intake" && (
                      <div
                        style={{
                          padding: 14,
                          borderRadius: 10,
                          border: "1px solid var(--accent-border)",
                          background: "var(--accent-soft-bg)",
                        }}
                      >
                        <strong>Stage 1 · Optional Intake Files Before Setup</strong>
                        <p className="muted" style={{ fontSize: 13, margin: "6px 0 10px" }}>
                          Before we build your initial athlete profile, would you like to upload any relevant files — such as a
                          lab stress test (<code>.pdf</code>), a Garmin stress/lactate test (<code>.fit</code>), or medical notes?
                        </p>
                        {firstUseState.queued_intake_files.length > 0 && (
                          <div style={{ display: "flex", flexDirection: "column", gap: 6, marginBottom: 10 }}>
                            {firstUseState.queued_intake_files.map((f) => (
                              <div
                                key={f.id}
                                style={{
                                  display: "flex",
                                  justifyContent: "space-between",
                                  alignItems: "center",
                                  padding: "6px 10px",
                                  borderRadius: 6,
                                  background: "var(--card)",
                                  border: "1px solid var(--border)",
                                  fontSize: 12,
                                }}
                              >
                                <span style={{ display: "flex", alignItems: "center", gap: 6 }}>
                                  <FileText size={13} />
                                  <strong>{f.file_name}</strong>
                                  <span className="muted">({f.kind})</span>
                                </span>
                                <button
                                  type="button"
                                  className="secondary"
                                  style={{ padding: "3px 8px", fontSize: 11 }}
                                  disabled={busy}
                                  onClick={() => void handleRemoveQueuedFile(f.id)}
                                >
                                  <Trash2 size={12} />
                                </button>
                              </div>
                            ))}
                          </div>
                        )}
                        {state.engine_mode !== "gemini_api" && (
                          <div
                            style={{
                              padding: 10,
                              borderRadius: 8,
                              border: "1px solid var(--border)",
                              background: "var(--card)",
                              marginBottom: 10,
                              display: "flex",
                              justifyContent: "space-between",
                              alignItems: "center",
                              gap: 10,
                              flexWrap: "wrap",
                              fontSize: 12.5,
                            }}
                          >
                            <span className="muted">
                              Gemini API key not configured. Add your key in Settings to synthesize your profile with AI, or continue with a local baseline profile.
                            </span>
                            <button
                              type="button"
                              className="secondary"
                              disabled={busy}
                              onClick={() => setTab("settings")}
                            >
                              Configure Gemini Key
                            </button>
                          </div>
                        )}
                        <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
                          <button className="secondary" disabled={busy} onClick={() => void handleStage1UploadFiles()}>
                            <Upload size={13} style={{ marginRight: 5, verticalAlign: "middle" }} />
                            Upload File(s)
                          </button>
                          <button
                            className="primary"
                            disabled={busy}
                            onClick={() => void handleContinueToProfileSynthesis()}
                          >
                            {firstUseState.queued_intake_files.length > 0
                              ? `Continue with ${firstUseState.queued_intake_files.length} file(s)`
                              : "Continue without files"}
                          </button>
                        </div>
                      </div>
                    )}

                    {firstUseStage === "profile_approval" && (
                      <div
                        style={{
                          padding: 12,
                          borderRadius: 10,
                          border: "1px solid var(--accent-border)",
                          background: "var(--accent-soft-bg)",
                          fontSize: 13,
                        }}
                      >
                        <strong>Stage 2 · Initial Profile &amp; Guardrail Clarification</strong>
                        <div className="muted" style={{ fontSize: 12, marginTop: 4 }}>
                          Review your Coach&apos;s consolidated <code>COACH_PROFILE.md</code> proposal below (including HR-First Governor and Pace Floor discussion). Click{" "}
                          <strong>Approve Initial Profile</strong> when ready to proceed to Garmin History Sync.
                        </div>
                      </div>
                    )}

                    {firstUseStage === "history_sync" && (
                      <div
                        id="stage-3-history-sync-card"
                        style={{
                          padding: 14,
                          borderRadius: 10,
                          border: "1px solid var(--accent-border)",
                          background: "var(--accent-soft-bg)",
                        }}
                      >
                        <strong>Stage 3 · Full Garmin History Sync &amp; Training Audit</strong>
                        <p className="muted" style={{ fontSize: 13, margin: "6px 0 10px" }}>
                          Your initial profile is approved. Sync your full Garmin history (plus 365-day wellness &amp; baseline calibration) to analyze your lifetime and yearly training blocks before generating your plan.
                        </p>
                        {syncProgressMsg && (
                          <div className="pill amber" style={{ marginBottom: 10 }}>
                            {syncProgressMsg}
                          </div>
                        )}
                        <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
                          <button
                            className="primary"
                            disabled={busy}
                            onClick={() => void handleRunHistorySyncStage(true)}
                          >
                            {busy ? "Syncing History…" : "Download Garmin History & Summarize"}
                          </button>
                          <button
                            className="secondary"
                            disabled={busy}
                            onClick={() => void handleRunHistorySyncStage(false)}
                          >
                            Use Existing Local History
                          </button>
                        </div>
                      </div>
                    )}

                    {firstUseStage === "plan_approval" && (
                      <div
                        style={{
                          padding: 14,
                          borderRadius: 10,
                          border: "1px solid var(--accent-border)",
                          background: "var(--bg)",
                        }}
                      >
                        <strong>Stage 4 · Confirm Block Structure &amp; Approve Training Plan</strong>
                        {firstUseState.history_summary_markdown && (
                          <div style={{ marginTop: 8, marginBottom: 10 }}>
                            <CoachMarkdown content={firstUseState.history_summary_markdown} />
                          </div>
                        )}
                        <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
                          <button
                            className="primary"
                            disabled={busy || state.engine_mode !== "gemini_api"}
                            onClick={() =>
                              void handleRequestConsolidatedPlan("3 weeks build + 1 week deload, polarized Z2 + 1 quality session")
                            }
                          >
                            Keep This Block Structure
                          </button>
                          <button
                            className="secondary"
                            disabled={busy}
                            onClick={() => {
                              setChatInput("Before drafting my training plan, I'd like to adjust my block structure: ");
                              chatInputRef.current?.focus();
                            }}
                          >
                            Adjust Structure
                          </button>
                          <button
                            className="secondary"
                            disabled={busy}
                            onClick={async () => {
                              await invoke("advance_first_use_stage", { stage: "active" });
                              await reload();
                            }}
                          >
                            Mark Coach Active
                          </button>
                        </div>
                      </div>
                    )}
                  </div>
                )}

                {coachError && (
                  <div className="pill red" style={{ marginBottom: 12, display: "block" }}>
                    {coachError}
                  </div>
                )}

                {layoutTier === "expanded" && messages.length === 0 && !isGuidedFirstUse && (() => {
                  const runnerChips = [
                    {
                      tag: "Runner",
                      label: "Analyze last run",
                      prompt: "Analyze my latest run in detail, including splits, heart rate drift, and pacing.",
                    },
                    {
                      tag: "Runner",
                      label: "Today's readiness check",
                      prompt: "Check today's gatekeeper readiness, recovery status, and recommended session.",
                    },
                    {
                      tag: "Runner",
                      label: "Audit aerobic decoupling & VT1",
                      prompt: "Audit aerobic decoupling, cardiac drift, and VT1 ceiling compliance across my recent easy runs.",
                    },
                    {
                      tag: "Runner",
                      label: "Lifetime & 365d history",
                      prompt: "Review my lifetime training overview and trailing 365-day block audit.",
                    },
                  ];
                  const hyroxChips = [
                    {
                      tag: "HYROX",
                      label: "Analyze compromised 1km run decay",
                      prompt:
                        "Analyze my latest HYROX / hybrid session's compromised 1km run decay and clean running efficiency.",
                    },
                    {
                      tag: "HYROX",
                      label: "Audit Run vs. Station split ratio",
                      prompt:
                        "Audit my Run vs. Station split ratio and Roxzone transitions from my latest HYROX sim.",
                    },
                    {
                      tag: "HYROX",
                      label: "Target weakest station session",
                      prompt:
                        "Design a targeted session for my weakest HYROX stations without compromising my aerobic running base.",
                    },
                    {
                      tag: "HYROX",
                      label: "Compare dual-benchmark 1km splits",
                      prompt:
                        "Compare my fresh 1km pace against compromised 1km race splits and estimate station fatigue cost.",
                    },
                  ];
                  const chips = hyroxEnabled ? [...hyroxChips, ...runnerChips] : runnerChips;
                  return (
                    <div className="starter-chips-grid" style={{ marginBottom: 12 }}>
                      {chips.map((q) => (
                        <button
                          key={`${q.tag}-${q.label}`}
                          type="button"
                          className="starter-chip-btn"
                          disabled={busy}
                          onClick={() => setChatInput(q.prompt)}
                        >
                          <span className={`starter-chip-tag ${q.tag === "HYROX" ? "hyrox" : ""}`}>{q.tag}</span>
                          <span>{q.label}</span>
                        </button>
                      ))}
                    </div>
                  );
                })()}

                {liveToolLabel && (
                  <div className="pill amber" style={{ marginBottom: 12 }}>
                    {liveToolLabel}
                  </div>
                )}

                {(() => {
                  const pendingIds = messages.flatMap((m) => [
                    ...(m.proposals ?? [])
                      .filter((p) => p.status === "pending_user_approval")
                      .map((p) => p.id),
                    ...(m.calendar_action_proposals ?? [])
                      .filter((p) => p.status === "pending")
                      .map((p) => p.id),
                  ]);
                  return (
                    <div className="chat-box">
                      {pendingIds.length > 0 && (
                        <button
                          type="button"
                          className="pending-jump-pill"
                          onClick={() =>
                            document
                              .getElementById(`proposal-${pendingIds[0]}`)
                              ?.scrollIntoView({ behavior: "smooth", block: "start" })
                          }
                        >
                          <ArrowUp size={13} />
                          {pendingIds.length === 1
                            ? "1 Proposal Pending"
                            : `${pendingIds.length} Proposals Pending`}
                        </button>
                      )}
                      {messages.map((m, i) =>
                        m.hiddenInUI ? (
                          <div key={i} id={m.anchorId} className="stage-divider-pill">
                            {m.stageLabel ?? "Guided Setup Step"}
                          </div>
                        ) : (
                          <div key={i} id={m.anchorId} className={`bubble ${m.role}`}>
                            {m.role === "assistant" ? (
                              m.text ? (
                                <CoachMarkdown content={m.text} />
                              ) : (
                                <div className="muted">{busy ? "Thinking…" : ""}</div>
                              )
                            ) : (
                              <div>{m.displayText ?? m.text}</div>
                            )}
                            {m.isStage3Audit && firstUseStage !== "active" && (
                              <div style={{ display: "flex", gap: 8, marginTop: 12, flexWrap: "wrap" }}>
                                <button
                                  type="button"
                                  className="primary"
                                  disabled={busy || state.engine_mode !== "gemini_api"}
                                  onClick={() =>
                                    void handleRequestConsolidatedPlan(
                                      "Keep historical block rhythm and progressive build/deload wave"
                                    )
                                  }
                                >
                                  Keep This Block Structure
                                </button>
                                <button
                                  type="button"
                                  className="secondary"
                                  disabled={busy}
                                  onClick={() => {
                                    setChatInput(
                                      "Before drafting my training plan, I'd like to adjust my block structure: "
                                    );
                                    chatInputRef.current?.focus();
                                  }}
                                >
                                  Adjust Structure
                                </button>
                              </div>
                            )}
                            {m.proposals?.map((p) => {
                              const approveLabel =
                                p.target_file === "COACH_PROFILE.md" && firstUseStage === "profile_approval"
                                  ? "Approve Initial Profile"
                                  : p.target_file === "TRAINING_PLAN.md" && firstUseStage === "plan_approval"
                                  ? "Approve Training Plan"
                                  : "Approve & Apply";
                              const isPending = p.status === "pending_user_approval";
                              const diffOpen = Boolean(expandedDiffIds[p.id]);
                              const renderActionButtons = () =>
                                isPending ? (
                                  <div style={{ display: "flex", gap: 8, flexWrap: "wrap", alignItems: "center" }}>
                                    <button
                                      type="button"
                                      className="primary"
                                      onClick={() => void handleProposalDecision(i, p.id, true)}
                                    >
                                      {approveLabel}
                                    </button>
                                    <button
                                      type="button"
                                      className="secondary"
                                      onClick={() => void handleProposalDecision(i, p.id, false)}
                                    >
                                      Reject / Request Changes
                                    </button>
                                  </div>
                                ) : null;
                              return (
                                <div key={p.id} id={`proposal-${p.id}`} className="proposal-card">
                                  <div className="proposal-header" style={{ flexWrap: "wrap", gap: 10 }}>
                                    <div>
                                      <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
                                        <div className="proposal-title">{p.target_file}</div>
                                        <span className={`pill ${p.status === "applied" ? "green" : p.status === "dismissed" ? "" : "accent"}`}>
                                          {isPending ? "Pending Approval" : p.status}
                                        </span>
                                      </div>
                                      <div className="muted" style={{ fontSize: 12.5, marginTop: 2 }}>
                                        {p.reason}
                                      </div>
                                    </div>
                                    <div className="proposal-header-actions">{renderActionButtons()}</div>
                                  </div>
                                  {p.expires_on && (
                                    <div className="muted" style={{ marginBottom: 8 }}>
                                      Expires: {p.expires_on}
                                    </div>
                                  )}
                                  <CoachMarkdown content={p.updated_section_markdown || p.diff_preview} />
                                  <div className="proposal-footer">
                                    {layoutTier === "compact" ? (
                                      <div className="proposal-footer-stacked">
                                        {isPending && (
                                          <button
                                            type="button"
                                            className="primary proposal-btn-approve"
                                            onClick={() => void handleProposalDecision(i, p.id, true)}
                                          >
                                            {approveLabel}
                                          </button>
                                        )}
                                        <div className={`proposal-secondary-row ${isPending ? "" : "single-col"}`}>
                                          {isPending && (
                                            <button
                                              type="button"
                                              className="secondary"
                                              onClick={() => void handleProposalDecision(i, p.id, false)}
                                            >
                                              Reject / Request Changes
                                            </button>
                                          )}
                                          <button
                                            type="button"
                                            aria-expanded={diffOpen}
                                            className="secondary"
                                            onClick={() =>
                                              setExpandedDiffIds((prev) => ({
                                                ...prev,
                                                [p.id]: !prev[p.id],
                                              }))
                                            }
                                          >
                                            {diffOpen ? "▾ View Raw Diff" : "▸ View Raw Diff"}
                                          </button>
                                        </div>
                                      </div>
                                    ) : (
                                      <div className="proposal-footer-bar">
                                        <button
                                          type="button"
                                          aria-expanded={diffOpen}
                                          className="secondary"
                                          style={{ fontSize: 12, padding: "4px 10px" }}
                                          onClick={() =>
                                            setExpandedDiffIds((prev) => ({
                                              ...prev,
                                              [p.id]: !prev[p.id],
                                            }))
                                          }
                                        >
                                          {diffOpen ? "▾ View Raw Diff" : "▸ View Raw Diff"}
                                        </button>
                                        {renderActionButtons()}
                                      </div>
                                    )}
                                    {diffOpen && <pre className="raw-diff-pre">{p.diff_preview}</pre>}
                                  </div>
                                </div>
                              );
                            })}
                            {m.calendar_action_proposals?.map((cp) => {
                              const isApplied = cp.status === "applied";
                              const isDismissed = cp.status === "dismissed";
                              const canAct = cp.status === "pending" || cp.status === "failed";
                              const opCount = cp.operations?.length ?? 0;
                              const badgeClass = isApplied
                                ? "green"
                                : isDismissed
                                ? ""
                                : cp.status === "failed"
                                ? "red"
                                : "accent";
                              const badgeLabel = isApplied
                                ? "Applied"
                                : isDismissed
                                ? "Dismissed"
                                : cp.status === "failed"
                                ? "Conflict / Error"
                                : "Pending";
                              return (
                                <div
                                  key={cp.id}
                                  id={`proposal-${cp.id}`}
                                  className={`proposal-card calendar-action-card ${cp.status === "failed" ? "has-error" : ""}`}
                                >
                                  <div className="proposal-header" style={{ flexWrap: "wrap", gap: 10 }}>
                                    <div style={{ minWidth: 0, flex: "1 1 220px" }}>
                                      <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
                                        <span className="proposal-title" style={{ display: "inline-flex", alignItems: "center", gap: 6 }}>
                                          <Calendar size={15} />
                                          Calendar Action
                                        </span>
                                        <span className="muted" style={{ fontSize: 12 }}>
                                          {opCount} change{opCount === 1 ? "" : "s"}
                                        </span>
                                        <span className={`pill ${badgeClass}`}>{badgeLabel}</span>
                                      </div>
                                      <div className="calendar-action-summary">{cp.summary}</div>
                                    </div>
                                    {layoutTier !== "compact" && (
                                      <div className="proposal-header-actions">
                                        {canAct ? (
                                          <div style={{ display: "flex", gap: 8, flexWrap: "wrap", alignItems: "center" }}>
                                            <button
                                              type="button"
                                              className="primary"
                                              onClick={() => void handleApplyCalendarAction(i, cp.id)}
                                            >
                                              Apply to Calendar
                                            </button>
                                            <button
                                              type="button"
                                              className="secondary"
                                              onClick={() => void handleDismissCalendarAction(i, cp.id)}
                                            >
                                              Dismiss
                                            </button>
                                          </div>
                                        ) : isApplied ? (
                                          <span className="pill green calendar-applied-badge">
                                            <Check size={13} />
                                            Applied to Calendar
                                          </span>
                                        ) : null}
                                      </div>
                                    )}
                                  </div>

                                  <div className="calendar-action-ops">
                                    {(cp.operations ?? []).map((op, opIdx) => {
                                      const line =
                                        cp.operation_summaries?.[opIdx] ?? formatCalendarOpFallback(op);
                                      return (
                                        <div key={`${cp.id}-op-${opIdx}`} className="calendar-action-op-row">
                                          <span className={`calendar-action-op-tag op-${op.action}`}>
                                            {op.action}
                                          </span>
                                          <span className="calendar-action-op-text">{line}</span>
                                        </div>
                                      );
                                    })}
                                  </div>

                                  {cp.error_message && (
                                    <div className="calendar-action-error">
                                      <AlertTriangle size={14} />
                                      <span>{cp.error_message}</span>
                                    </div>
                                  )}

                                  {layoutTier === "compact" && (
                                    <div className="proposal-footer">
                                      {canAct ? (
                                        <div className="proposal-footer-stacked">
                                          <button
                                            type="button"
                                            className="primary proposal-btn-approve"
                                            onClick={() => void handleApplyCalendarAction(i, cp.id)}
                                          >
                                            Apply to Calendar
                                          </button>
                                          <button
                                            type="button"
                                            className="secondary"
                                            onClick={() => void handleDismissCalendarAction(i, cp.id)}
                                          >
                                            Dismiss
                                          </button>
                                        </div>
                                      ) : isApplied ? (
                                        <span className="pill green calendar-applied-badge">
                                          <Check size={13} />
                                          Applied to Calendar
                                        </span>
                                      ) : null}
                                    </div>
                                  )}
                                </div>
                              );
                            })}
                          </div>
                        )
                      )}
                    </div>
                  );
                })()}
              </div>
            </div>

            <div className="coach-bottom-dock">
              {layoutTier !== "expanded" && messages.length === 0 && !isGuidedFirstUse && (() => {
                const runnerChips = [
                  {
                    tag: "Runner",
                    label: "Analyze last run",
                    prompt: "Analyze my latest run in detail, including splits, heart rate drift, and pacing.",
                  },
                  {
                    tag: "Runner",
                    label: "Today's readiness",
                    prompt: "Check today's gatekeeper readiness, recovery status, and recommended session.",
                  },
                  {
                    tag: "Runner",
                    label: "Decoupling & VT1",
                    prompt: "Audit aerobic decoupling, cardiac drift, and VT1 ceiling compliance across my recent easy runs.",
                  },
                  {
                    tag: "Runner",
                    label: "Lifetime & 365d",
                    prompt: "Review my lifetime training overview and trailing 365-day block audit.",
                  },
                ];
                const hyroxChips = [
                  {
                    tag: "HYROX",
                    label: "Compromised 1km decay",
                    prompt:
                      "Analyze my latest HYROX / hybrid session's compromised 1km run decay and clean running efficiency.",
                  },
                  {
                    tag: "HYROX",
                    label: "Run vs. Station ratio",
                    prompt:
                      "Audit my Run vs. Station split ratio and Roxzone transitions from my latest HYROX sim.",
                  },
                  {
                    tag: "HYROX",
                    label: "Weakest station session",
                    prompt:
                      "Design a targeted session for my weakest HYROX stations without compromising my aerobic running base.",
                  },
                  {
                    tag: "HYROX",
                    label: "Dual-benchmark 1km",
                    prompt:
                      "Compare my fresh 1km pace against compromised 1km race splits and estimate station fatigue cost.",
                  },
                ];
                const chips = hyroxEnabled ? [...hyroxChips, ...runnerChips] : runnerChips;
                return (
                  <div className="coach-quick-strip">
                    <div className="coach-quick-strip-inner">
                      {chips.map((q) => (
                        <button
                          key={`${q.tag}-${q.label}`}
                          type="button"
                          className="starter-chip-btn"
                          disabled={busy}
                          onClick={() => setChatInput(q.prompt)}
                        >
                          {(layoutTier !== "compact" || q.tag === "HYROX") && (
                            <span className={`starter-chip-tag ${q.tag === "HYROX" ? "hyrox" : ""}`}>{q.tag}</span>
                          )}
                          <span>{q.label}</span>
                        </button>
                      ))}
                    </div>
                  </div>
                );
              })()}

              {layoutTier !== "expanded" && !isGuidedFirstUse && firstUseState.queued_intake_files.length > 0 && (
                <div className="coach-attachments-strip">
                  <div className="coach-attachments-strip-inner">
                    {firstUseState.queued_intake_files.map((f) => (
                      <span key={f.id} className="pill" style={{ fontSize: 11.5 }}>
                        <FileText size={11} />
                        <span>{f.file_name}</span>
                        <button
                          type="button"
                          aria-label={`Remove ${f.file_name}`}
                          style={{
                            border: "none",
                            background: "transparent",
                            color: "inherit",
                            cursor: "pointer",
                            padding: 0,
                            display: "inline-flex",
                          }}
                          onClick={() => void handleRemoveQueuedFile(f.id)}
                        >
                          ×
                        </button>
                      </span>
                    ))}
                  </div>
                </div>
              )}

              {voiceRecording ? (
                <div className={layoutTier === "expanded" ? "voice-rec-bar expanded" : "coach-composer"}>
                  <div className="voice-rec-bar-inner">
                    <span className="voice-rec-dot" aria-hidden="true" />
                    <span className="voice-rec-timer">
                      {formatVoiceTimer(voiceElapsedSec)} / {formatVoiceTimer(MAX_VOICE_DURATION_SEC)}
                    </span>
                    <span className="muted" style={{ fontSize: 12.5, flex: 1 }}>
                      {voiceProcessing ? "Encoding voice check-in…" : "Recording check-in…"}
                    </span>
                    <button
                      type="button"
                      className="secondary coach-attach-btn"
                      aria-label="Cancel voice recording"
                      title="Cancel recording"
                      disabled={voiceProcessing}
                      onClick={cancelVoiceCheckIn}
                    >
                      <X size={16} />
                    </button>
                    <button
                      type="button"
                      className="primary coach-send-btn"
                      aria-label="Send voice check-in"
                      title="Send voice check-in"
                      disabled={voiceProcessing}
                      onClick={() => void finishAndSendVoiceCheckIn()}
                    >
                      <ArrowUp size={18} />
                    </button>
                  </div>
                </div>
              ) : layoutTier === "expanded" ? (
                <div style={{ display: "flex", gap: 10, marginTop: 14, alignItems: "center" }}>
                  <input
                    ref={chatInputRef}
                    placeholder="Ask your coach…"
                    value={chatInput}
                    onChange={(e) => setChatInput(e.target.value)}
                    onKeyDown={(e) => {
                      if (e.key === "Enter") void handleSendCoach();
                    }}
                  />
                  <button
                    type="button"
                    className="secondary coach-mic-btn"
                    aria-label="Record voice check-in"
                    title="Voice Check-In (up to 90s)"
                    disabled={busy || voiceProcessing}
                    onClick={() => void startVoiceCheckIn()}
                  >
                    <Mic size={17} />
                  </button>
                  <button className="primary" disabled={busy} onClick={handleSendCoach}>
                    Send
                  </button>
                </div>
              ) : (
                <div className="coach-composer">
                  <div className="coach-composer-inner">
                    <button
                      type="button"
                      className="secondary coach-attach-btn"
                      aria-label="Attach file"
                      title="Attach file"
                      disabled={busy}
                      onClick={() => void handleStage1UploadFiles()}
                    >
                      <Paperclip size={18} />
                    </button>
                    <input
                      ref={chatInputRef}
                      className="coach-composer-input"
                      placeholder="Ask your coach..."
                      value={chatInput}
                      onChange={(e) => setChatInput(e.target.value)}
                      onKeyDown={(e) => {
                        if (e.key === "Enter" && !busy && chatInput.trim()) void handleSendCoach();
                      }}
                    />
                    {!busy && (
                      <button
                        type="button"
                        className="secondary coach-mic-btn"
                        aria-label="Record voice check-in"
                        title="Voice Check-In (up to 90s)"
                        disabled={voiceProcessing}
                        onClick={() => void startVoiceCheckIn()}
                      >
                        <Mic size={17} />
                      </button>
                    )}
                    {busy ? (
                      <button
                        type="button"
                        className="primary coach-send-btn"
                        aria-label="Stop"
                        title="Stop response"
                        onClick={handleStopCoach}
                      >
                        <Square size={14} fill="currentColor" />
                      </button>
                    ) : (
                      <button
                        type="button"
                        className="primary coach-send-btn"
                        aria-label="Send"
                        title="Send"
                        disabled={!chatInput.trim()}
                        onClick={handleSendCoach}
                      >
                        <ArrowUp size={18} />
                      </button>
                    )}
                  </div>
                </div>
              )}
            </div>
          </div>
        )}

        {tab === "settings" && (
          <div className="settings-cards-grid">
            <div className="card">
              <div className="card-header" style={{ marginBottom: 8 }}>
                <div>
                  <h3 style={{ margin: 0 }}>Appearance</h3>
                  <div className="muted" style={{ fontSize: 12.5 }}>
                    Matches system light or dark mode by default, or pins a theme.
                  </div>
                </div>
                <div className="theme-segmented" role="radiogroup" aria-label="Theme mode">
                  {(["system", "dark", "light"] as ThemeMode[]).map((mode) => (
                    <button
                      key={mode}
                      type="button"
                      className={`theme-seg-btn ${themeMode === mode ? "active" : ""}`}
                      onClick={async () => {
                        applyThemeMode(mode);
                        try {
                          await invoke("set_theme_mode", { mode });
                        } catch {
                          // Local theme preference still applies immediately
                        }
                      }}
                    >
                      {mode.charAt(0).toUpperCase() + mode.slice(1)}
                    </button>
                  ))}
                </div>
              </div>
            </div>

            <div className="card">
              <div className="card-header" style={{ marginBottom: 8 }}>
                <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
                  <Bell size={16} />
                  <div>
                    <h3 style={{ margin: 0 }}>Morning Readiness Notifications</h3>
                    <div className="muted" style={{ fontSize: 12.5 }}>
                      Polls after this time until last night&apos;s sleep syncs (12:00 fallback). Local to this device.
                    </div>
                  </div>
                </div>
                <span
                  className={`pill ${morningNotifConfig.enabled ? "green" : ""}`}
                  style={
                    morningNotifConfig.enabled
                      ? undefined
                      : { background: "rgba(128,128,128,0.16)", color: "var(--muted)" }
                  }
                >
                  {morningNotifConfig.enabled ? "Enabled" : "Off"}
                </span>
              </div>

              <div
                style={{
                  display: "flex",
                  gap: 12,
                  alignItems: "center",
                  flexWrap: "wrap",
                  marginBottom: 10,
                }}
              >
                <button
                  type="button"
                  className={morningNotifConfig.enabled ? "primary" : "secondary"}
                  disabled={morningNotifBusy}
                  onClick={async () => {
                    const nextEnabled = !morningNotifConfig.enabled;
                    setMorningNotifBusy(true);
                    setMorningNotifError(null);
                    setMorningNotifStatus(null);
                    try {
                      const saved = await invoke<MorningNotificationConfig>(
                        "save_morning_notification_config",
                        {
                          enabled: nextEnabled,
                          timeHhmm: morningNotifConfig.time_hhmm,
                        }
                      );
                      setMorningNotifConfig(saved);
                      window.SplitsAndroidNotifications?.setEnabled(saved.enabled);
                    } catch (err) {
                      setMorningNotifError(err instanceof Error ? err.message : String(err));
                    } finally {
                      setMorningNotifBusy(false);
                    }
                  }}
                >
                  Daily Morning Briefing: {morningNotifConfig.enabled ? "On" : "Off"}
                </button>

                <label style={{ display: "flex", alignItems: "center", gap: 8, fontSize: 13 }}>
                  <span className="muted">Earliest Alert Time</span>
                  <input
                    type="time"
                    value={morningNotifConfig.time_hhmm}
                    disabled={morningNotifBusy}
                    onChange={async (e) => {
                      const nextTime = e.target.value;
                      if (!nextTime) return;
                      setMorningNotifBusy(true);
                      setMorningNotifError(null);
                      setMorningNotifStatus(null);
                      try {
                        const saved = await invoke<MorningNotificationConfig>(
                          "save_morning_notification_config",
                          {
                            enabled: morningNotifConfig.enabled,
                            timeHhmm: nextTime,
                          }
                        );
                        setMorningNotifConfig(saved);
                      } catch (err) {
                        setMorningNotifError(err instanceof Error ? err.message : String(err));
                      } finally {
                        setMorningNotifBusy(false);
                      }
                    }}
                  />
                </label>
              </div>

              {(isMobilePlatform || morningNotifPermGranted === false) && (
                <div
                  style={{
                    display: "flex",
                    alignItems: "center",
                    justifyContent: "space-between",
                    gap: 10,
                    flexWrap: "wrap",
                    marginBottom: 10,
                    fontSize: 12.5,
                  }}
                >
                  <span className="muted">
                    Notification permission:{" "}
                    <strong>
                      {morningNotifPermGranted === true
                        ? "Granted"
                        : morningNotifPermGranted === false
                        ? "Not allowed"
                        : "Unknown"}
                    </strong>
                  </span>
                  {morningNotifPermGranted !== true && (
                    <button
                      type="button"
                      className="secondary"
                      disabled={morningNotifBusy}
                      onClick={async () => {
                        setMorningNotifError(null);
                        try {
                          const perm = await requestPermission();
                          setMorningNotifPermGranted(perm === "granted");
                        } catch (err) {
                          setMorningNotifError(err instanceof Error ? err.message : String(err));
                        }
                      }}
                    >
                      Allow Notifications
                    </button>
                  )}
                </div>
              )}

              <div style={{ display: "flex", alignItems: "center", gap: 10, flexWrap: "wrap" }}>
                <button
                  type="button"
                  className="secondary"
                  disabled={morningNotifBusy}
                  onClick={async () => {
                    setMorningNotifBusy(true);
                    setMorningNotifError(null);
                    setMorningNotifStatus(null);
                    try {
                      let granted = morningNotifPermGranted;
                      if (granted !== true) {
                        const perm = await requestPermission();
                        granted = perm === "granted";
                        setMorningNotifPermGranted(granted);
                      }
                      const payload = await invoke<MorningNotificationPayload>(
                        "send_test_morning_notification"
                      );
                      if (isMobilePlatform && window.SplitsAndroidNotifications) {
                        window.SplitsAndroidNotifications.postTest(payload.title, payload.body);
                      }
                      setMorningNotifStatus(`Sent: ${payload.title}`);
                    } catch (err) {
                      setMorningNotifError(err instanceof Error ? err.message : String(err));
                    } finally {
                      setMorningNotifBusy(false);
                    }
                  }}
                >
                  {morningNotifBusy ? "Sending…" : "Send Test Notification"}
                </button>
                {morningNotifStatus && (
                  <span className="pill green" style={{ fontSize: 12 }}>
                    {morningNotifStatus}
                  </span>
                )}
              </div>
              {morningNotifError && (
                <div className="key-status-err" style={{ marginTop: 8, fontSize: 12.5 }}>
                  {morningNotifError}
                </div>
              )}
            </div>

            <div className="card">
              <h3>Execution Mode</h3>
              <div style={{ display: "flex", gap: 10, marginBottom: 10, flexWrap: "wrap" }}>
                {(["self_contained", "external_server"] as ExecutionMode[]).map((mode) => (
                  <button
                    key={mode}
                    className={state.settings.execution_mode === mode ? "primary" : "secondary"}
                    onClick={async () => {
                      await invoke("set_execution_mode", { mode });
                      await reload();
                    }}
                  >
                    {mode === "self_contained"
                      ? isMobilePlatform
                        ? "Self-Contained (On-Device)"
                        : "Self-Contained (On-PC)"
                      : "External Server"}
                  </button>
                ))}
              </div>
              {isMobilePlatform ? (
                <div className="muted">Managed app storage (synced via Google Drive)</div>
              ) : (
                <>
                  <div className="muted">Shared directory: {state.shared_dir}</div>
                  <div style={{ display: "flex", gap: 10, marginTop: 10 }}>
                    <button
                      className="secondary"
                      onClick={async () => {
                        const selected = await open({ directory: true, multiple: false });
                        if (typeof selected === "string") {
                          await invoke("set_custom_shared_dir", { path: selected });
                          await reload();
                        }
                      }}
                    >
                      Choose Custom Folder…
                    </button>
                    {state.settings.custom_shared_coach_directory_path && (
                      <button
                        className="secondary"
                        onClick={async () => {
                          await invoke("set_custom_shared_dir", { path: null });
                          await reload();
                        }}
                      >
                        Reset to Default
                      </button>
                    )}
                  </div>
                </>
              )}
            </div>

            <div className="card">
              <div className="card-header" style={{ marginBottom: 8 }}>
                <div>
                  <h3 style={{ margin: 0 }}>Cloud Sync (Google Drive)</h3>
                  <div className="muted" style={{ fontSize: 12.5 }}>
                    Private <code>appDataFolder</code> sync for coaching plans, readiness, and Living Markdown (~50 KB).
                  </div>
                </div>
                <span
                  className={`pill ${cloudSyncStatus?.connected ? "green" : ""}`}
                  style={
                    cloudSyncStatus?.connected
                      ? undefined
                      : { background: "rgba(128,128,128,0.16)", color: "var(--muted)" }
                  }
                >
                  {cloudSyncStatus?.connected ? "Connected" : "Not Connected"}
                </span>
              </div>

              {cloudSyncStatus?.last_sync_at && (
                <div className="muted" style={{ fontSize: 12.5, marginBottom: 8 }}>
                  Last sync: {new Date(cloudSyncStatus.last_sync_at).toLocaleString()}
                </div>
              )}

              {cloudSyncStatus?.last_report && !cloudSyncStatus.last_report.error && (
                <div style={{ marginBottom: 10 }}>
                  <span className="pill green" style={{ fontFamily: "monospace", fontSize: 12 }}>
                    {cloudSyncStatus.last_report.pushed.length} pushed ·{" "}
                    {cloudSyncStatus.last_report.pulled.length} pulled ·{" "}
                    {cloudSyncStatus.last_report.equal.length} equal
                  </span>
                </div>
              )}

              {(cloudSyncError || cloudSyncStatus?.last_report?.error) && (
                <div className="key-status-err" style={{ marginBottom: 10 }}>
                  {cloudSyncError || cloudSyncStatus?.last_report?.error}
                </div>
              )}

              {cloudSyncActionMsg && (
                <div className="key-status-ok" style={{ marginBottom: 10 }}>
                  {cloudSyncActionMsg}
                </div>
              )}

              <label
                style={{
                  display: "flex",
                  alignItems: "center",
                  gap: 8,
                  fontSize: 13,
                  marginBottom: 12,
                  cursor: "pointer",
                }}
              >
                <input
                  type="checkbox"
                  style={{ width: "auto" }}
                  checked={cloudSyncStatus?.sync_api_keys ?? true}
                  disabled={cloudSyncBusy}
                  onChange={async (e) => {
                    const enabled = e.target.checked;
                    setCloudSyncBusy(true);
                    setCloudSyncError(null);
                    setCloudSyncActionMsg(null);
                    try {
                      const nextStatus = await invoke<CloudSyncStatus>("set_cloud_sync_api_keys", {
                        enabled,
                      });
                      setCloudSyncStatus(nextStatus);
                      setCloudSyncActionMsg(
                        enabled
                          ? "Garmin & Gemini API key sync enabled."
                          : "Garmin & Gemini API key sync disabled."
                      );
                    } catch (err) {
                      setCloudSyncError(err instanceof Error ? err.message : String(err));
                    } finally {
                      setCloudSyncBusy(false);
                    }
                  }}
                />
                <span>Sync Garmin &amp; Gemini API keys across devices</span>
              </label>

              <details style={{ marginBottom: 12 }}>
                <summary style={{ cursor: "pointer", fontWeight: 600, fontSize: 13 }}>
                  Advanced · Custom OAuth Client (Optional)
                </summary>
                <div style={{ display: "flex", flexDirection: "column", gap: 8, marginTop: 10 }}>
                  <div>
                    <label className="muted" style={{ fontSize: 12 }}>Client ID</label>
                    <input
                      type="text"
                      placeholder="1234567890-abc.apps.googleusercontent.com"
                      value={googleClientIdInput}
                      onChange={(e) => {
                        setGoogleClientIdInput(e.target.value);
                        setCloudSyncError(null);
                      }}
                    />
                  </div>
                  {!isMobilePlatform && (
                    <div>
                      <label className="muted" style={{ fontSize: 12 }}>Client Secret (Desktop)</label>
                      <input
                        type="password"
                        placeholder={
                          cloudSyncStatus?.has_client_secret
                            ? "Saved (enter new secret to replace)"
                            : "Optional for PKCE desktop clients"
                        }
                        value={googleClientSecretInput}
                        onChange={(e) => {
                          setGoogleClientSecretInput(e.target.value);
                          setCloudSyncError(null);
                        }}
                      />
                    </div>
                  )}
                  <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
                    <button
                      type="button"
                      className="secondary"
                      disabled={cloudSyncBusy || !googleClientIdInput.trim()}
                      onClick={async () => {
                        setCloudSyncBusy(true);
                        setCloudSyncError(null);
                        setCloudSyncActionMsg(null);
                        try {
                          const nextStatus = await invoke<CloudSyncStatus>("save_google_drive_client_config", {
                            clientId: googleClientIdInput.trim(),
                            clientSecret: isMobilePlatform
                              ? null
                              : googleClientSecretInput.trim()
                              ? googleClientSecretInput.trim()
                              : null,
                          });
                          setCloudSyncStatus(nextStatus);
                          setGoogleClientSecretInput("");
                          setCloudSyncActionMsg("Google OAuth client config saved (credentials.json).");
                        } catch (err) {
                          setCloudSyncError(err instanceof Error ? err.message : String(err));
                        } finally {
                          setCloudSyncBusy(false);
                        }
                      }}
                    >
                      Save Client Config
                    </button>
                    {cloudSyncStatus?.connected && (
                      <button
                        type="button"
                        className="secondary"
                        disabled={cloudSyncBusy || (!googleClientIdInput.trim() && !cloudSyncStatus?.has_client_id)}
                        onClick={() => void handleGoogleDriveSignIn()}
                      >
                        {cloudSyncBusy ? "Working…" : "Reconnect Account"}
                      </button>
                    )}
                  </div>
                </div>
              </details>

              <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
                {!cloudSyncStatus?.connected ? (
                  <button
                    type="button"
                    className="primary"
                    disabled={cloudSyncBusy || (!googleClientIdInput.trim() && !cloudSyncStatus?.has_client_id)}
                    onClick={() => void handleGoogleDriveSignIn()}
                  >
                    {cloudSyncBusy ? "Working…" : "Sign in with Google"}
                  </button>
                ) : (
                  <>
                    <button
                      type="button"
                      className="primary"
                      disabled={cloudSyncBusy}
                      onClick={async () => {
                        setCloudSyncBusy(true);
                        setCloudSyncError(null);
                        setCloudSyncActionMsg(null);
                        try {
                          const report = await invoke<CloudSyncReport>("sync_google_drive_now");
                          const nextStatus = await invoke<CloudSyncStatus>("get_cloud_sync_status");
                          setCloudSyncStatus(nextStatus);
                          if (report.error) {
                            setCloudSyncError(report.error);
                          } else {
                            setCloudSyncActionMsg(
                              `Sync complete: ${report.pushed.length} pushed · ${report.pulled.length} pulled · ${report.equal.length} equal`
                            );
                          }
                          if (report.pulled.length > 0) {
                            await reload();
                          }
                        } catch (err) {
                          setCloudSyncError(err instanceof Error ? err.message : String(err));
                        } finally {
                          setCloudSyncBusy(false);
                        }
                      }}
                    >
                      {cloudSyncBusy ? "Syncing…" : "Sync Now"}
                    </button>
                    <button
                      type="button"
                      className="secondary"
                      disabled={cloudSyncBusy}
                      style={{ color: "var(--red)" }}
                      onClick={async () => {
                        setCloudSyncBusy(true);
                        setCloudSyncError(null);
                        setCloudSyncActionMsg(null);
                        try {
                          const nextStatus = await invoke<CloudSyncStatus>("disconnect_google_drive");
                          setCloudSyncStatus(nextStatus);
                          setCloudSyncActionMsg("Disconnected from Google Drive.");
                        } catch (err) {
                          setCloudSyncError(err instanceof Error ? err.message : String(err));
                        } finally {
                          setCloudSyncBusy(false);
                        }
                      }}
                    >
                      Disconnect
                    </button>
                  </>
                )}
              </div>
            </div>

            <div className="card">
              <h3>Garmin Connect API Key</h3>
              <p className="muted" style={{ marginTop: 0, marginBottom: 10 }}>
                Status:{" "}
                <strong>{state.has_garmin_key ? "Saved locally (credentials.json)" : "Not set"}</strong>
              </p>
              <div className="key-input-group">
                <input
                  type={showSettingsGarminKey ? "text" : "password"}
                  placeholder={state.has_garmin_key ? "Saved (paste new key to replace)" : "Garmin Personal API Key"}
                  value={garminKeyInput}
                  onChange={(e) => {
                    setGarminKeyInput(e.target.value);
                    setGarminVerifyStatus(null);
                  }}
                />
                <button
                  type="button"
                  className="secondary"
                  aria-label={showSettingsGarminKey ? "Hide Garmin API key" : "Show Garmin API key"}
                  onClick={() => setShowSettingsGarminKey((v) => !v)}
                >
                  {showSettingsGarminKey ? <EyeOff size={15} /> : <Eye size={15} />}
                </button>
                <button
                  type="button"
                  className="primary"
                  disabled={garminVerifyBusy || !garminKeyInput.trim()}
                  onClick={async () => {
                    setGarminVerifyBusy(true);
                    setGarminVerifyStatus(null);
                    try {
                      await invoke("verify_garmin_key", { key: garminKeyInput.trim() });
                      setGarminKeyInput("");
                      setGarminVerifyStatus({
                        ok: true,
                        text: "Connected (HTTP 200) — saved locally (credentials.json).",
                      });
                      await reload();
                    } catch (err) {
                      setGarminVerifyStatus({
                        ok: false,
                        text: err instanceof Error ? err.message : String(err),
                      });
                    } finally {
                      setGarminVerifyBusy(false);
                    }
                  }}
                >
                  {garminVerifyBusy ? "Validating…" : "Verify & Save"}
                </button>
                <button
                  type="button"
                  className="secondary"
                  disabled={garminVerifyBusy || (!state.has_garmin_key && !garminKeyInput)}
                  onClick={async () => {
                    await invoke("save_garmin_key", { key: "" });
                    setGarminKeyInput("");
                    setGarminVerifyStatus({ ok: true, text: "Garmin Personal API key cleared." });
                    await reload();
                  }}
                >
                  Clear
                </button>
              </div>
              {garminVerifyStatus && (
                <div
                  className={garminVerifyStatus.ok ? "key-status-ok" : "key-status-err"}
                  style={{ marginTop: 8 }}
                >
                  {garminVerifyStatus.text}
                </div>
              )}
              <div
                style={{
                  marginTop: 14,
                  paddingTop: 12,
                  borderTop: "1px solid var(--border)",
                  display: "flex",
                  alignItems: "center",
                  justifyContent: "space-between",
                  gap: 12,
                  flexWrap: "wrap",
                }}
              >
                <div>
                  <div style={{ fontSize: 13.5, fontWeight: 600 }}>Full Lifetime Activity Backfill</div>
                  <div className="muted" style={{ fontSize: 12 }}>
                    {(state.total_activities_count ?? state.activities.length).toLocaleString()} workouts indexed ·{" "}
                    {state.lifetime_backfill_completed
                      ? "Full lifetime history & GPS coordinates synced"
                      : "Only recent workouts synced — run backfill to load full multi-year history"}
                  </div>
                  {backfillStatus && (
                    <div className="muted" style={{ fontSize: 12, marginTop: 4, color: "var(--accent-primary)" }}>
                      {backfillStatus}
                    </div>
                  )}
                </div>
                <button
                  type="button"
                  className={state.lifetime_backfill_completed ? "secondary" : "primary"}
                  disabled={!state.has_garmin_key || backfillBusy}
                  onClick={() => void handleFullHistoryBackfill()}
                  style={{ display: "inline-flex", alignItems: "center", gap: 6 }}
                >
                  <Download size={14} />
                  {backfillBusy ? "Backfilling History…" : "Full History Backfill"}
                </button>
              </div>
            </div>

            <div className="card">
              <h3>AI &amp; Models</h3>
              <p className="muted" style={{ marginTop: 0, marginBottom: 12 }}>
                Default model &amp; thinking level for background takes and new Coach sessions (override anytime from the Coach pill).
              </p>
              <div className="form-row">
                <div>
                  <label className="muted">Global Model</label>
                  <select
                    value={modelSettings.global_model_id}
                    onChange={async (e) => {
                      await invoke("save_global_model_settings", {
                        modelId: e.target.value,
                        thinkingLevel: modelSettings.global_thinking_level,
                      });
                      await reload();
                    }}
                  >
                    {GEMINI_MODEL_OPTIONS.map((opt) => (
                      <option key={opt.id} value={opt.id}>
                        {opt.label}
                      </option>
                    ))}
                  </select>
                </div>
                <div>
                  <label className="muted">Global Thinking Level</label>
                  <select
                    value={modelSettings.global_thinking_level}
                    onChange={async (e) => {
                      await invoke("save_global_model_settings", {
                        modelId: modelSettings.global_model_id,
                        thinkingLevel: e.target.value,
                      });
                      await reload();
                    }}
                  >
                    <option value="LOW">Low</option>
                    <option value="MEDIUM">Medium</option>
                    <option value="HIGH">High</option>
                  </select>
                </div>
              </div>
              <div className="muted" style={{ marginBottom: 8, marginTop: 6 }}>
                Gemini API Key (Saved locally — credentials.json):{" "}
                <strong>{state.has_gemini_key ? "Saved" : "Not set (Clipboard Packet mode)"}</strong>
              </div>
              <div className="key-input-group">
                <input
                  type={showSettingsGeminiKey ? "text" : "password"}
                  placeholder={state.has_gemini_key ? "Saved (paste new key to replace)" : "AIza..."}
                  value={geminiKeyInput}
                  onChange={(e) => {
                    setGeminiKeyInput(e.target.value);
                    setGeminiVerifyStatus(null);
                  }}
                />
                <button
                  type="button"
                  className="secondary"
                  aria-label={showSettingsGeminiKey ? "Hide Gemini API key" : "Show Gemini API key"}
                  onClick={() => setShowSettingsGeminiKey((v) => !v)}
                >
                  {showSettingsGeminiKey ? <EyeOff size={15} /> : <Eye size={15} />}
                </button>
                <button
                  type="button"
                  className="primary"
                  disabled={!geminiKeyInput.trim() || geminiVerifyBusy}
                  onClick={async () => {
                    await invoke("save_gemini_key", { key: geminiKeyInput.trim() });
                    setGeminiKeyInput("");
                    setGeminiVerifyStatus({ ok: true, text: "Saved locally (credentials.json)." });
                    await reload();
                  }}
                >
                  Save
                </button>
                <button
                  type="button"
                  className="secondary"
                  disabled={geminiVerifyBusy || (!geminiKeyInput.trim() && !state.has_gemini_key)}
                  onClick={async () => {
                    setGeminiVerifyBusy(true);
                    setGeminiVerifyStatus(null);
                    try {
                      const candidate = geminiKeyInput.trim();
                      const res = await invoke<{ ok: boolean; http_status: number; message?: string; persisted?: boolean }>(
                        "verify_gemini_key",
                        {
                          key: candidate ? candidate : null,
                          persist: Boolean(candidate),
                        }
                      );
                      setGeminiVerifyStatus({
                        ok: true,
                        text: res.message || `Connected (HTTP ${res.http_status})`,
                      });
                      if (candidate) {
                        setGeminiKeyInput("");
                        await reload();
                      }
                    } catch (err) {
                      setGeminiVerifyStatus({
                        ok: false,
                        text: err instanceof Error ? err.message : String(err),
                      });
                    } finally {
                      setGeminiVerifyBusy(false);
                    }
                  }}
                >
                  {geminiVerifyBusy ? "Verifying…" : "Verify"}
                </button>
                <button
                  type="button"
                  className="secondary"
                  disabled={geminiVerifyBusy || (!state.has_gemini_key && !geminiKeyInput)}
                  onClick={async () => {
                    await invoke("save_gemini_key", { key: "" });
                    setGeminiKeyInput("");
                    setGeminiVerifyStatus({ ok: true, text: "Gemini API key cleared." });
                    await reload();
                  }}
                >
                  Clear
                </button>
              </div>
              {geminiVerifyStatus && (
                <div
                  className={geminiVerifyStatus.ok ? "key-status-ok" : "key-status-err"}
                  style={{ marginTop: 8 }}
                >
                  {geminiVerifyStatus.text}
                </div>
              )}
            </div>

            <div className="card">
              <h3>Intervals.icu (Wireless Garmin Push)</h3>
              <p className="muted" style={{ marginTop: 0, marginBottom: 10 }}>
                Status:{" "}
                <strong>
                  {state.has_intervals_api_key ? "Saved locally (credentials.json)" : "Not set"}
                </strong>
              </p>
              <div className="key-input-group">
                <input
                  type={showSettingsIntervalsKey ? "text" : "password"}
                  placeholder={
                    state.has_intervals_api_key
                      ? "Saved (paste new API key to replace)"
                      : "Intervals.icu API Key"
                  }
                  value={intervalsKeyInput}
                  onChange={(e) => {
                    setIntervalsKeyInput(e.target.value);
                    setIntervalsStatus(null);
                  }}
                />
                <button
                  type="button"
                  className="secondary"
                  aria-label={
                    showSettingsIntervalsKey
                      ? "Hide Intervals.icu API key"
                      : "Show Intervals.icu API key"
                  }
                  onClick={() => setShowSettingsIntervalsKey((v) => !v)}
                >
                  {showSettingsIntervalsKey ? <EyeOff size={15} /> : <Eye size={15} />}
                </button>
                <button
                  type="button"
                  className="primary"
                  disabled={!intervalsKeyInput.trim() || intervalsTestBusy}
                  onClick={async () => {
                    setIntervalsStatus(null);
                    try {
                      await invoke("save_intervals_api_key", { key: intervalsKeyInput.trim() });
                      setIntervalsKeyInput("");
                      setIntervalsStatus({
                        ok: true,
                        text: "Intervals.icu API key saved locally (credentials.json).",
                      });
                      await reload();
                    } catch (err) {
                      setIntervalsStatus({
                        ok: false,
                        text: err instanceof Error ? err.message : String(err),
                      });
                    }
                  }}
                >
                  Save
                </button>
                <button
                  type="button"
                  className="secondary"
                  disabled={
                    intervalsTestBusy ||
                    (!intervalsKeyInput.trim() && !state.has_intervals_api_key)
                  }
                  onClick={async () => {
                    setIntervalsTestBusy(true);
                    setIntervalsStatus(null);
                    try {
                      const candidate = intervalsKeyInput.trim();
                      const info = await invoke<{ id: string; name: string }>(
                        "test_intervals_connection",
                        { key: candidate ? candidate : null }
                      );
                      setIntervalsStatus({
                        ok: true,
                        text: `Connected as ${info.name}`,
                      });
                      if (candidate) {
                        setIntervalsKeyInput("");
                        await reload();
                      }
                    } catch (err) {
                      setIntervalsStatus({
                        ok: false,
                        text: err instanceof Error ? err.message : String(err),
                      });
                    } finally {
                      setIntervalsTestBusy(false);
                    }
                  }}
                >
                  {intervalsTestBusy ? "Testing…" : "Test Connection"}
                </button>
                <button
                  type="button"
                  className="secondary"
                  disabled={
                    intervalsTestBusy ||
                    (!state.has_intervals_api_key && !intervalsKeyInput)
                  }
                  onClick={async () => {
                    await invoke("clear_intervals_api_key");
                    setIntervalsKeyInput("");
                    setIntervalsStatus({ ok: true, text: "Intervals.icu API key cleared." });
                    await reload();
                  }}
                >
                  Clear
                </button>
              </div>
              {intervalsStatus && (
                <div
                  className={intervalsStatus.ok ? "key-status-ok" : "key-status-err"}
                  style={{ marginTop: 8 }}
                >
                  {intervalsStatus.text}
                </div>
              )}
              <p className="muted" style={{ marginTop: 10, marginBottom: 0, fontSize: 12 }}>
                In Intervals.icu: Settings → Connections → Garmin Connect → enable Upload planned workouts; copy API Key from Developer Settings.
              </p>
            </div>

            {(() => {
              const activeProfile: UserProfile = draftProfile ??
                state.user_profile ?? {
                  athlete_type: "runner",
                  onboarding_completed: true,
                  runner_config: {
                    primary_distance: null,
                    hr_first_governor: true,
                    pace_floor_sec_per_km: null,
                    z2_range_bpm: null,
                    z3_range_bpm: null,
                    lthr_bpm: null,
                    vt1_bpm: null,
                    vt2_bpm: null,
                    vt1_pace_sec_per_km: null,
                    vt2_pace_sec_per_km: null,
                    max_hr_bpm: null,
                    resting_hr_bpm: null,
                  },
                  hyrox_config: {
                    division: null,
                    watch_logging_mode: null,
                    target_total_time_sec: null,
                    fresh_1km_pace_sec: null,
                    compromised_1km_target_sec: null,
                    weak_stations: [],
                  },
                };
              const showRunner =
                activeProfile.athlete_type === "runner" || activeProfile.athlete_type === "hybrid_both";
              const showHyrox =
                activeProfile.athlete_type === "hyrox" || activeProfile.athlete_type === "hybrid_both";
              const divisionValue =
                activeProfile.hyrox_config.division ??
                draftConfig.objective.hybridProfile?.division ??
                "Men Open";
              const latestGarminWeight = state.latest_garmin_weight ?? null;
              const isGarminWeightLocked = Boolean(latestGarminWeight?.is_fresh);
              const isGarminWeightStale = Boolean(latestGarminWeight && !latestGarminWeight.is_fresh);
              const standardDivisions = [
                "Men Open",
                "Men Pro",
                "Women Open",
                "Women Pro",
                "Doubles",
                "Relay",
              ];
              const watchModeValue = activeProfile.hyrox_config.watch_logging_mode ?? "Manual Laps";
              const standardWatchModes = [
                "Manual Laps",
                "Multisport/Cardio",
                "Connect IQ ROXFIT/RoxTrack",
              ];
              const setZoneBound = (zone: "z2" | "z3", idx: 0 | 1, raw: string) => {
                const cleaned = sanitizeHrInput(raw);
                const parsed = cleaned ? Number(cleaned) : null;
                const prev =
                  zone === "z2" ? activeProfile.runner_config.z2_range_bpm : activeProfile.runner_config.z3_range_bpm;
                const nextPair: [number, number] | null =
                  parsed === null && (!prev || prev[idx === 0 ? 1 : 0] === 0)
                    ? null
                    : idx === 0
                    ? [parsed ?? 0, prev?.[1] ?? parsed ?? 0]
                    : [prev?.[0] ?? parsed ?? 0, parsed ?? 0];
                setDraftProfile({
                  ...activeProfile,
                  runner_config: {
                    ...activeProfile.runner_config,
                    ...(zone === "z2" ? { z2_range_bpm: nextPair } : { z3_range_bpm: nextPair }),
                  },
                });
              };
              return (
                <div className="card settings-card-wide">
                  <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center", marginBottom: 12, flexWrap: "wrap", gap: 8 }}>
                    <h3 style={{ margin: 0 }}>Athlete Profile</h3>
                    <button className="secondary" onClick={() => setShowOnboarding(true)}>
                      Edit Athlete Profile / Re-run Onboarding
                    </button>
                  </div>

                  <div style={{ marginBottom: 14 }}>
                    <label className="muted" style={{ display: "block", marginBottom: 6 }}>
                      Training Discipline
                    </label>
                    <div style={{ display: "inline-flex", gap: 6, flexWrap: "wrap" }}>
                      {(
                        [
                          { id: "runner", label: "Running" },
                          { id: "hyrox", label: "HYROX" },
                          { id: "hybrid_both", label: "Hybrid (Mixed)" },
                        ] as { id: AthleteType; label: string }[]
                      ).map((opt) => (
                        <button
                          key={opt.id}
                          type="button"
                          className={activeProfile.athlete_type === opt.id ? "primary" : "secondary"}
                          onClick={async () => {
                            const nextDiscipline: TrainingDiscipline =
                              opt.id === "hyrox"
                                ? "hyrox"
                                : opt.id === "hybrid_both"
                                ? "hybrid"
                                : "running";
                            const nextGoal: GoalType =
                              opt.id === "runner"
                                ? draftConfig.objective.goalType === "hybrid_hyrox"
                                  ? "race"
                                  : draftConfig.objective.goalType
                                : "hybrid_hyrox";
                            const nextConfig: AthleteConfig = {
                              ...draftConfig,
                              discipline: nextDiscipline,
                              objective: { ...draftConfig.objective, goalType: nextGoal },
                            };
                            const nextProfile: UserProfile = {
                              ...activeProfile,
                              athlete_type: opt.id,
                            };
                            setDraftProfile(nextProfile);
                            setDraftConfig(nextConfig);
                            await invoke("save_athlete_config", { config: nextConfig });
                            await invoke("save_user_profile", { profile: nextProfile });
                            setStatusMsg(`Training discipline updated to ${opt.label}.`);
                            await reload();
                          }}
                        >
                          {opt.label}
                        </button>
                      ))}
                    </div>
                  </div>

                  <div className="form-row">
                    <div>
                      <label className="muted">Display Name</label>
                      <input
                        value={draftConfig.specs.displayName}
                        onChange={(e) =>
                          setDraftConfig({ ...draftConfig, specs: { ...draftConfig.specs, displayName: e.target.value } })
                        }
                      />
                    </div>
                    <div>
                      <label className="muted">
                        Weight (kg){isGarminWeightLocked ? " (Garmin Connect Synced)" : ""}
                      </label>
                      <input
                        type="number"
                        step="0.1"
                        disabled={isGarminWeightLocked}
                        value={
                          isGarminWeightLocked && latestGarminWeight
                            ? latestGarminWeight.weight_kg
                            : (draftConfig.specs.weightKg ?? "")
                        }
                        onChange={(e) => {
                          const v = e.target.value ? Number(e.target.value) : null;
                          setDraftConfig({
                            ...draftConfig,
                            specs: {
                              ...draftConfig.specs,
                              weightKg: v,
                              weightBaselineConfirmed: Boolean(v && v > 0),
                            },
                          });
                        }}
                      />
                      {isGarminWeightLocked && latestGarminWeight && (
                        <div className="muted" style={{ fontSize: 11, marginTop: 4 }}>
                          Synced from Garmin Connect ({latestGarminWeight.date}) — authoritative
                        </div>
                      )}
                      {isGarminWeightStale && latestGarminWeight && (
                        <div className="muted" style={{ fontSize: 11, marginTop: 4 }}>
                          Last Garmin weigh-in was &gt;14 days ago ({latestGarminWeight.date}) — manual override enabled
                        </div>
                      )}
                    </div>
                    <div>
                      <label className="muted">Goal Type</label>
                      <select
                        value={draftConfig.objective.goalType}
                        onChange={(e) => {
                          const prevGoal = draftConfig.objective.goalType;
                          const nextGoal = e.target.value as GoalType;
                          let nextDist = draftConfig.objective.raceDistanceKm ?? null;
                          if (nextGoal === "couch_to_5k") {
                            setDistancePreset("5k");
                            setRaceDistanceInput("5.0");
                            nextDist = 5.0;
                          } else if (nextGoal === "race") {
                            if (distancePreset === "none") {
                              setDistancePreset("5k");
                              setRaceDistanceInput("5.0");
                              nextDist = 5.0;
                            }
                          } else if (prevGoal === "couch_to_5k" || prevGoal === "race") {
                            setDistancePreset("none");
                            setRaceDistanceInput("");
                            nextDist = null;
                          }
                          setDraftConfig({
                            ...draftConfig,
                            objective: {
                              ...draftConfig.objective,
                              goalType: nextGoal,
                              raceDistanceKm: nextDist,
                            },
                          });
                        }}
                      >
                        <option value="general_fitness">General Fitness</option>
                        <option value="base_building">Base Building</option>
                        <option value="race">Target Race</option>
                        <option value="return_from_injury">Return from Injury</option>
                        <option value="return_to_running">Back to Running (Re-Entry)</option>
                        <option value="couch_to_5k">Couch to 5K (C25K)</option>
                        {(showHyrox || draftConfig.objective.goalType === "hybrid_hyrox") && (
                          <option value="hybrid_hyrox">Hyrox / Hybrid Athlete</option>
                        )}
                      </select>
                    </div>
                    <div>
                      <label className="muted">Target Distance</label>
                      <div style={{ display: "flex", gap: 8, alignItems: "center" }}>
                        <select
                          value={distancePreset}
                          onChange={(e) => {
                            const nextPreset = e.target.value as RaceDistancePreset;
                            setDistancePreset(nextPreset);
                            const km = presetDistanceKm(nextPreset);
                            if (km !== null) {
                              setRaceDistanceInput(km.toFixed(1));
                              setDraftConfig({
                                ...draftConfig,
                                objective: { ...draftConfig.objective, raceDistanceKm: km },
                              });
                            } else if (nextPreset === "none") {
                              setRaceDistanceInput("");
                              setDraftConfig({
                                ...draftConfig,
                                objective: { ...draftConfig.objective, raceDistanceKm: null },
                              });
                            }
                          }}
                        >
                          {RACE_DISTANCE_PRESETS.filter(
                            (p) => p.id !== "none" || draftConfig.objective.goalType !== "race"
                          ).map((p) => (
                            <option key={p.id} value={p.id}>
                              {p.label}
                            </option>
                          ))}
                        </select>
                        {distancePreset !== "none" && (
                          <div style={{ display: "flex", alignItems: "center", gap: 4, flexShrink: 0 }}>
                            <input
                              type="number"
                              step="0.1"
                              min="0"
                              style={{ width: 78 }}
                              placeholder="km"
                              value={raceDistanceInput}
                              onChange={(e) => {
                                const raw = e.target.value;
                                setRaceDistanceInput(raw);
                                const norm = raw.replace(",", ".").trim();
                                if (!norm) {
                                  if (
                                    distancePreset !== "custom" &&
                                    draftConfig.objective.goalType !== "race"
                                  ) {
                                    setDistancePreset("none");
                                  }
                                  setDraftConfig({
                                    ...draftConfig,
                                    objective: { ...draftConfig.objective, raceDistanceKm: null },
                                  });
                                } else {
                                  const parsed = Number(norm);
                                  if (Number.isFinite(parsed) && parsed > 0) {
                                    setDistancePreset(
                                      presetFromDistanceKm(
                                        parsed,
                                        draftConfig.objective.goalType !== "race"
                                      )
                                    );
                                    setDraftConfig({
                                      ...draftConfig,
                                      objective: { ...draftConfig.objective, raceDistanceKm: parsed },
                                    });
                                  }
                                }
                              }}
                            />
                            <span className="muted" style={{ fontSize: 12 }}>km</span>
                          </div>
                        )}
                      </div>
                    </div>
                    <div>
                      <label className="muted">Race / Event Name (optional)</label>
                      <input
                        placeholder="Optional (e.g., City 5K)"
                        value={draftConfig.objective.raceName ?? ""}
                        onChange={(e) =>
                          setDraftConfig({
                            ...draftConfig,
                            objective: {
                              ...draftConfig.objective,
                              raceName: e.target.value.trim() ? e.target.value : null,
                            },
                          })
                        }
                      />
                    </div>
                    <div>
                      <label className="muted">Target Finish Time (optional)</label>
                      <input
                        placeholder="HH:MM:SS — leave blank if goal is to finish"
                        value={draftConfig.objective.targetTimeDescription ?? ""}
                        onChange={(e) =>
                          setDraftConfig({
                            ...draftConfig,
                            objective: {
                              ...draftConfig.objective,
                              targetTimeDescription: e.target.value.trim() ? e.target.value : null,
                            },
                          })
                        }
                      />
                    </div>
                  </div>
                  {draftConfig.objective.goalType === "couch_to_5k" && (
                    <div style={{ color: "var(--accent-primary)", fontSize: 12, marginTop: 6 }}>
                      C25K targets a progressive 8-9 week buildup from run-walk intervals to 5.0 km continuous running.
                    </div>
                  )}

                  {showRunner && (
                    <div style={{ borderTop: "1px solid var(--border)", paddingTop: 12, marginTop: 12 }}>
                      <h4 style={{ margin: "0 0 8px" }}>Runner Thresholds</h4>
                      <div className="form-row">
                        <div>
                          <label className="muted">Primary Distance</label>
                          <input
                            placeholder="e.g. Half Marathon, Marathon"
                            value={activeProfile.runner_config.primary_distance ?? ""}
                            onChange={(e) =>
                              setDraftProfile({
                                ...activeProfile,
                                runner_config: {
                                  ...activeProfile.runner_config,
                                  primary_distance: e.target.value || null,
                                },
                              })
                            }
                          />
                        </div>
                        <div>
                          <label className="muted">VT1 (bpm)</label>
                          <input
                            type="text"
                            inputMode="numeric"
                            maxLength={3}
                            value={activeProfile.runner_config.vt1_bpm ?? draftConfig.specs.vt1CeilingBPM ?? ""}
                            onChange={(e) => {
                              const cleaned = sanitizeHrInput(e.target.value);
                              const v = cleaned ? Number(cleaned) : null;
                              setDraftConfig({
                                ...draftConfig,
                                specs: { ...draftConfig.specs, vt1CeilingBPM: v },
                              });
                              setDraftProfile({
                                ...activeProfile,
                                runner_config: { ...activeProfile.runner_config, vt1_bpm: v },
                              });
                            }}
                          />
                        </div>
                        <div>
                          <label className="muted">VT2 (bpm)</label>
                          <input
                            type="text"
                            inputMode="numeric"
                            maxLength={3}
                            value={activeProfile.runner_config.vt2_bpm ?? ""}
                            onChange={(e) => {
                              const cleaned = sanitizeHrInput(e.target.value);
                              setDraftProfile({
                                ...activeProfile,
                                runner_config: {
                                  ...activeProfile.runner_config,
                                  vt2_bpm: cleaned ? Number(cleaned) : null,
                                },
                              });
                            }}
                          />
                        </div>
                        <div>
                          <label className="muted">VT1 Pace (mm:ss/km)</label>
                          <input
                            placeholder="e.g. 5:00"
                            value={vt1PaceInput}
                            onChange={(e) => setVt1PaceInput(e.target.value)}
                          />
                        </div>
                        <div>
                          <label className="muted">VT2 Pace (mm:ss/km)</label>
                          <input
                            placeholder="e.g. 4:15"
                            value={vt2PaceInput}
                            onChange={(e) => setVt2PaceInput(e.target.value)}
                          />
                        </div>
                        <div>
                          <label className="muted">LTHR (bpm)</label>
                          <input
                            type="text"
                            inputMode="numeric"
                            maxLength={3}
                            value={activeProfile.runner_config.lthr_bpm ?? ""}
                            onChange={(e) => {
                              const cleaned = sanitizeHrInput(e.target.value);
                              setDraftProfile({
                                ...activeProfile,
                                runner_config: {
                                  ...activeProfile.runner_config,
                                  lthr_bpm: cleaned ? Number(cleaned) : null,
                                },
                              });
                            }}
                          />
                        </div>
                        <div>
                          <label className="muted">Max HR (bpm)</label>
                          <input
                            type="text"
                            inputMode="numeric"
                            maxLength={3}
                            value={activeProfile.runner_config.max_hr_bpm ?? draftConfig.specs.maxHR ?? ""}
                            onChange={(e) => {
                              const cleaned = sanitizeHrInput(e.target.value);
                              const v = cleaned ? Number(cleaned) : null;
                              setDraftConfig({ ...draftConfig, specs: { ...draftConfig.specs, maxHR: v } });
                              setDraftProfile({
                                ...activeProfile,
                                runner_config: { ...activeProfile.runner_config, max_hr_bpm: v },
                              });
                            }}
                          />
                        </div>
                        <div>
                          <label className="muted">Resting HR baseline (bpm)</label>
                          <input
                            type="text"
                            inputMode="numeric"
                            maxLength={3}
                            placeholder={
                              autoRhrMedian30d != null
                                ? `Auto (30-day median: ${autoRhrMedian30d} bpm)`
                                : "Auto (30-day median)"
                            }
                            value={draftConfig.specs.restingHRBaseline ?? ""}
                            onChange={(e) => {
                              const cleaned = sanitizeHrInput(e.target.value);
                              const parsed = cleaned ? Number(cleaned) : null;
                              const v = parsed && parsed > 0 ? parsed : null;
                              setDraftConfig({
                                ...draftConfig,
                                specs: { ...draftConfig.specs, restingHRBaseline: v },
                              });
                              setDraftProfile({
                                ...activeProfile,
                                runner_config: { ...activeProfile.runner_config, resting_hr_bpm: v },
                              });
                            }}
                          />
                          {draftConfig.specs.restingHRBaseline != null &&
                          draftConfig.specs.restingHRBaseline > 0 ? (
                            <div
                              style={{
                                display: "flex",
                                alignItems: "center",
                                gap: 8,
                                marginTop: 4,
                                flexWrap: "wrap",
                              }}
                            >
                              <span className="muted" style={{ fontSize: 11, color: "#E9A84C" }}>
                                Manual override active
                              </span>
                              <button
                                type="button"
                                className="secondary"
                                style={{ padding: "2px 8px", fontSize: 11 }}
                                onClick={async () => {
                                  const nextConfig: AthleteConfig = {
                                    ...draftConfig,
                                    specs: { ...draftConfig.specs, restingHRBaseline: null },
                                  };
                                  const nextProfile: UserProfile = {
                                    ...activeProfile,
                                    runner_config: {
                                      ...activeProfile.runner_config,
                                      resting_hr_bpm: null,
                                    },
                                  };
                                  setDraftConfig(nextConfig);
                                  setDraftProfile(nextProfile);
                                  await invoke("save_athlete_config", { config: nextConfig });
                                  await invoke("save_user_profile", { profile: nextProfile });
                                  setStatusMsg(
                                    autoRhrMedian30d != null
                                      ? `Resting HR baseline set to Auto (30-day median: ${autoRhrMedian30d} bpm).`
                                      : "Resting HR baseline set to Auto (30-day median)."
                                  );
                                  await reload();
                                }}
                              >
                                Use Auto (30-day median)
                              </button>
                            </div>
                          ) : (
                            <div className="muted" style={{ fontSize: 11, marginTop: 4 }}>
                              {autoRhrMedian30d != null
                                ? `Auto-tracking 30-day median (${autoRhrMedian30d} bpm). Enter a number only to pin an override.`
                                : "Auto 30-day median activates once >= 5 valid days are synced."}
                            </div>
                          )}
                        </div>
                        <div>
                          <label className="muted">Z2 Min (bpm)</label>
                          <input
                            type="text"
                            inputMode="numeric"
                            maxLength={3}
                            value={activeProfile.runner_config.z2_range_bpm?.[0] ?? ""}
                            onChange={(e) => setZoneBound("z2", 0, e.target.value)}
                          />
                        </div>
                        <div>
                          <label className="muted">Z2 Max (bpm)</label>
                          <input
                            type="text"
                            inputMode="numeric"
                            maxLength={3}
                            value={activeProfile.runner_config.z2_range_bpm?.[1] ?? ""}
                            onChange={(e) => setZoneBound("z2", 1, e.target.value)}
                          />
                        </div>
                        <div>
                          <label className="muted">Z3 Min (bpm)</label>
                          <input
                            type="text"
                            inputMode="numeric"
                            maxLength={3}
                            value={activeProfile.runner_config.z3_range_bpm?.[0] ?? ""}
                            onChange={(e) => setZoneBound("z3", 0, e.target.value)}
                          />
                        </div>
                        <div>
                          <label className="muted">Z3 Max (bpm)</label>
                          <input
                            type="text"
                            inputMode="numeric"
                            maxLength={3}
                            value={activeProfile.runner_config.z3_range_bpm?.[1] ?? ""}
                            onChange={(e) => setZoneBound("z3", 1, e.target.value)}
                          />
                        </div>
                      </div>
                    </div>
                  )}

                  {showHyrox && (
                    <div style={{ borderTop: "1px solid var(--border)", paddingTop: 12, marginTop: 12 }}>
                      <h4 style={{ margin: "0 0 8px" }}>HYROX / Hybrid Configuration</h4>
                      <div className="form-row">
                        <div>
                          <label className="muted">Hyrox Division</label>
                          <select
                            value={divisionValue}
                            onChange={(e) => {
                              const div = e.target.value || null;
                              setDraftProfile({
                                ...activeProfile,
                                hyrox_config: { ...activeProfile.hyrox_config, division: div },
                              });
                              setDraftConfig({
                                ...draftConfig,
                                objective: {
                                  ...draftConfig.objective,
                                  hybridProfile: {
                                    division: div,
                                    focusStations: activeProfile.hyrox_config.weak_stations,
                                    weeklyHybridSessionsTarget:
                                      draftConfig.objective.hybridProfile?.weeklyHybridSessionsTarget ?? 3,
                                  },
                                },
                              });
                            }}
                          >
                            {!standardDivisions.includes(divisionValue) && divisionValue && (
                              <option value={divisionValue}>{divisionValue}</option>
                            )}
                            {standardDivisions.map((d) => (
                              <option key={d} value={d}>
                                {d}
                              </option>
                            ))}
                          </select>
                        </div>
                        <div>
                          <label className="muted">Watch Logging Mode</label>
                          <select
                            value={watchModeValue}
                            onChange={(e) =>
                              setDraftProfile({
                                ...activeProfile,
                                hyrox_config: {
                                  ...activeProfile.hyrox_config,
                                  watch_logging_mode: e.target.value || null,
                                },
                              })
                            }
                          >
                            {!standardWatchModes.includes(watchModeValue) && watchModeValue && (
                              <option value={watchModeValue}>{watchModeValue}</option>
                            )}
                            {standardWatchModes.map((m) => (
                              <option key={m} value={m}>
                                {m}
                              </option>
                            ))}
                          </select>
                        </div>
                        <div>
                          <label className="muted">Target Total Time (h:mm:ss)</label>
                          <input
                            placeholder="e.g. 1:15:00"
                            value={hyroxTargetTimeInput}
                            onChange={(e) => setHyroxTargetTimeInput(e.target.value)}
                          />
                        </div>
                        <div>
                          <label className="muted">Fresh 1km Pace (mm:ss/km)</label>
                          <input
                            placeholder="e.g. 4:15"
                            value={fresh1kmInput}
                            onChange={(e) => setFresh1kmInput(e.target.value)}
                          />
                        </div>
                        <div>
                          <label className="muted">Compromised 1km Target (mm:ss/km)</label>
                          <input
                            placeholder="e.g. 4:35"
                            value={compromised1kmInput}
                            onChange={(e) => setCompromised1kmInput(e.target.value)}
                          />
                        </div>
                        <div>
                          <label className="muted">Weak Stations (comma-separated)</label>
                          <input
                            placeholder="e.g. Sled Push, Wall Balls, SkiErg"
                            value={activeProfile.hyrox_config.weak_stations.join(", ")}
                            onChange={(e) => {
                              const weak = e.target.value
                                .split(",")
                                .map((s) => s.trim())
                                .filter(Boolean);
                              setDraftProfile({
                                ...activeProfile,
                                hyrox_config: { ...activeProfile.hyrox_config, weak_stations: weak },
                              });
                              setDraftConfig({
                                ...draftConfig,
                                objective: {
                                  ...draftConfig.objective,
                                  hybridProfile: {
                                    division: activeProfile.hyrox_config.division,
                                    focusStations: weak,
                                    weeklyHybridSessionsTarget:
                                      draftConfig.objective.hybridProfile?.weeklyHybridSessionsTarget ?? 3,
                                  },
                                },
                              });
                            }}
                          />
                        </div>
                        <div>
                          <label className="muted">Hybrid Sessions / Week</label>
                          <input
                            type="number"
                            value={draftConfig.objective.hybridProfile?.weeklyHybridSessionsTarget ?? ""}
                            onChange={(e) =>
                              setDraftConfig({
                                ...draftConfig,
                                objective: {
                                  ...draftConfig.objective,
                                  hybridProfile: {
                                    division:
                                      draftConfig.objective.hybridProfile?.division ??
                                      activeProfile.hyrox_config.division,
                                    focusStations:
                                      draftConfig.objective.hybridProfile?.focusStations ??
                                      activeProfile.hyrox_config.weak_stations,
                                    weeklyHybridSessionsTarget: e.target.value ? Number(e.target.value) : null,
                                  },
                                },
                              })
                            }
                          />
                        </div>
                      </div>
                    </div>
                  )}

                  <div style={{ borderTop: "1px solid var(--border)", paddingTop: 12, marginTop: 12 }}>
                    <h4 style={{ margin: "0 0 8px" }}>Advanced · Pace &amp; HR Guardrails</h4>
                    <div className="form-row">
                      <div>
                        <label style={{ display: "flex", alignItems: "center", gap: 8, fontSize: 13, marginBottom: 6 }}>
                          <input
                            type="checkbox"
                            style={{ width: "auto" }}
                            checked={draftConfig.medical.enforceEasyHRCeiling}
                            onChange={(e) =>
                              setDraftConfig({
                                ...draftConfig,
                                medical: { ...draftConfig.medical, enforceEasyHRCeiling: e.target.checked },
                              })
                            }
                          />
                          HR-First Governor (enforce Easy HR ceiling)
                        </label>
                        <input
                          type="text"
                          inputMode="numeric"
                          maxLength={3}
                          placeholder="Easy HR Ceiling (bpm)"
                          value={draftConfig.medical.easyHRCeilingBPM ?? ""}
                          onChange={(e) => {
                            const cleaned = sanitizeHrInput(e.target.value);
                            setDraftConfig({
                              ...draftConfig,
                              medical: {
                                ...draftConfig.medical,
                                easyHRCeilingBPM: cleaned ? Number(cleaned) : null,
                              },
                            });
                          }}
                        />
                      </div>
                      <div>
                        <label style={{ display: "flex", alignItems: "center", gap: 8, fontSize: 13, marginBottom: 6 }}>
                          <input
                            type="checkbox"
                            style={{ width: "auto" }}
                            checked={draftConfig.medical.enforcePaceFloor}
                            onChange={(e) =>
                              setDraftConfig({
                                ...draftConfig,
                                medical: { ...draftConfig.medical, enforcePaceFloor: e.target.checked },
                              })
                            }
                          />
                          Hard Pace Floor (mm:ss/km)
                        </label>
                        <input
                          placeholder="e.g. 6:30"
                          value={paceFloorInput}
                          onChange={(e) => setPaceFloorInput(e.target.value)}
                        />
                      </div>
                      <div>
                        <label className="muted">Min Rest Between Runs (h)</label>
                        <input
                          type="number"
                          value={draftConfig.medical.minRestHoursBetweenRuns ?? ""}
                          onChange={(e) =>
                            setDraftConfig({
                              ...draftConfig,
                              medical: {
                                ...draftConfig.medical,
                                minRestHoursBetweenRuns: e.target.value ? Number(e.target.value) : null,
                              },
                            })
                          }
                        />
                      </div>
                    </div>
                  </div>

                  <div style={{ borderTop: "1px solid var(--border)", paddingTop: 12, marginTop: 12, marginBottom: 14 }}>
                    <div
                      style={{
                        display: "flex",
                        justifyContent: "space-between",
                        alignItems: "center",
                        gap: 8,
                        flexWrap: "wrap",
                        marginBottom: 8,
                      }}
                    >
                      <h4 style={{ margin: 0 }}>Cross-Training Availability</h4>
                      <div style={{ display: "flex", gap: 6, alignItems: "center" }}>
                        <select
                          style={{ width: "auto", padding: "5px 8px", fontSize: 12 }}
                          value={newXtModality}
                          onChange={(e) => setNewXtModality(e.target.value as CrossTrainingModality)}
                        >
                          {CROSS_TRAINING_MODALITIES.map((m) => (
                            <option key={m.id} value={m.id}>
                              {m.label}
                            </option>
                          ))}
                        </select>
                        <button
                          type="button"
                          className="secondary"
                          style={{ display: "flex", alignItems: "center", gap: 4, padding: "5px 10px", fontSize: 12 }}
                          onClick={() => {
                            const existing = draftConfig.availability.crossTrainingProfile ?? [];
                            setDraftConfig({
                              ...draftConfig,
                              availability: {
                                ...draftConfig.availability,
                                crossTrainingProfile: [
                                  ...existing,
                                  createDefaultCrossTrainingSlot(newXtModality),
                                ],
                              },
                            });
                          }}
                        >
                          <Plus size={13} /> Add Modality
                        </button>
                      </div>
                    </div>

                    <div style={{ marginBottom: 10 }}>
                      <label className="muted">Cross-training notes (e.g. cycling, swimming)</label>
                      <input
                        placeholder="Optional free-text notes"
                        value={draftConfig.availability.crossTrainingNotes}
                        onChange={(e) =>
                          setDraftConfig({
                            ...draftConfig,
                            availability: {
                              ...draftConfig.availability,
                              crossTrainingNotes: e.target.value,
                            },
                          })
                        }
                      />
                    </div>

                    {(() => {
                      const slots: CrossTrainingSlot[] =
                        draftConfig.availability.crossTrainingProfile ?? [];
                      if (slots.length === 0) {
                        return (
                          <div className="muted" style={{ fontSize: 12 }}>
                            No structured cross-training modalities configured. Add one to enable low-impact impact-block substitutions.
                          </div>
                        );
                      }
                      const updateSlot = (idx: number, patch: Partial<CrossTrainingSlot>) => {
                        const next = slots.map((s, i) => (i === idx ? { ...s, ...patch } : s));
                        setDraftConfig({
                          ...draftConfig,
                          availability: {
                            ...draftConfig.availability,
                            crossTrainingProfile: next,
                          },
                        });
                      };
                      const removeSlot = (idx: number) => {
                        const next = slots.filter((_, i) => i !== idx);
                        setDraftConfig({
                          ...draftConfig,
                          availability: {
                            ...draftConfig.availability,
                            crossTrainingProfile: next,
                          },
                        });
                      };
                      return (
                        <div style={{ display: "flex", flexDirection: "column", gap: 10 }}>
                          {slots.map((slot, idx) => (
                            <div
                              key={idx}
                              style={{
                                padding: 10,
                                borderRadius: 8,
                                border: "1px solid var(--border)",
                                background: "var(--bg)",
                                display: "flex",
                                flexDirection: "column",
                                gap: 8,
                              }}
                            >
                              <div style={{ display: "flex", gap: 8, alignItems: "center", flexWrap: "wrap" }}>
                                <select
                                  style={{ width: "auto", minWidth: 160 }}
                                  value={slot.modality}
                                  onChange={(e) =>
                                    updateSlot(idx, {
                                      modality: e.target.value as CrossTrainingModality,
                                    })
                                  }
                                >
                                  {CROSS_TRAINING_MODALITIES.map((m) => (
                                    <option key={m.id} value={m.id}>
                                      {m.label}
                                    </option>
                                  ))}
                                </select>
                                <select
                                  style={{ width: "auto", minWidth: 140 }}
                                  value={slot.impactLevel}
                                  onChange={(e) =>
                                    updateSlot(idx, {
                                      impactLevel: e.target.value as CrossTrainingImpactLevel,
                                    })
                                  }
                                >
                                  {CROSS_TRAINING_IMPACT_LEVELS.map((lvl) => (
                                    <option key={lvl.id} value={lvl.id}>
                                      {lvl.label}
                                    </option>
                                  ))}
                                </select>
                                <div style={{ flex: 1 }} />
                                <button
                                  type="button"
                                  className="secondary"
                                  title="Remove cross-training modality"
                                  style={{ padding: "5px 8px", color: "var(--red)" }}
                                  onClick={() => removeSlot(idx)}
                                >
                                  <Trash2 size={14} />
                                </button>
                              </div>

                              <div style={{ display: "flex", gap: 5, flexWrap: "wrap" }}>
                                {ISO_WEEKDAY_SHORT.map(({ day, label }) => {
                                  const isOn = slot.availableDays.includes(day);
                                  return (
                                    <button
                                      key={day}
                                      type="button"
                                      className={isOn ? "primary" : "secondary"}
                                      style={{ padding: "3px 8px", fontSize: 11 }}
                                      onClick={() => {
                                        const nextDays = isOn
                                          ? slot.availableDays.filter((d) => d !== day)
                                          : [...slot.availableDays, day].sort((a, b) => a - b);
                                        updateSlot(idx, { availableDays: nextDays });
                                      }}
                                    >
                                      {label}
                                    </button>
                                  );
                                })}
                              </div>

                              <div style={{ display: "flex", gap: 12, flexWrap: "wrap", alignItems: "center" }}>
                                <label style={{ display: "flex", alignItems: "center", gap: 6, fontSize: 12 }}>
                                  <span className="muted">Max/wk</span>
                                  <input
                                    type="number"
                                    min={0}
                                    max={14}
                                    style={{ width: 64 }}
                                    value={slot.maxSessionsPerWeek}
                                    onChange={(e) =>
                                      updateSlot(idx, {
                                        maxSessionsPerWeek: Math.max(0, Number(e.target.value) || 0),
                                      })
                                    }
                                  />
                                </label>
                                <label style={{ display: "flex", alignItems: "center", gap: 6, fontSize: 12 }}>
                                  <span className="muted">Max min</span>
                                  <input
                                    type="number"
                                    min={0}
                                    max={300}
                                    style={{ width: 72 }}
                                    value={slot.maxMinutesPerSession}
                                    onChange={(e) =>
                                      updateSlot(idx, {
                                        maxMinutesPerSession: Math.max(0, Number(e.target.value) || 0),
                                      })
                                    }
                                  />
                                </label>
                                <label style={{ display: "flex", alignItems: "center", gap: 6, fontSize: 12 }}>
                                  <span className="muted">HR offset (bpm)</span>
                                  <input
                                    type="number"
                                    placeholder="-8"
                                    style={{ width: 72 }}
                                    value={slot.hrOffsetBpm ?? ""}
                                    onChange={(e) => {
                                      const raw = e.target.value.trim();
                                      updateSlot(idx, {
                                        hrOffsetBpm: raw === "" ? null : Math.trunc(Number(raw)),
                                      });
                                    }}
                                  />
                                </label>
                              </div>

                              <input
                                placeholder="Equipment notes (optional, e.g. Zwift trainer, 25m pool)"
                                style={{ fontSize: 12 }}
                                value={slot.equipmentNotes}
                                onChange={(e) =>
                                  updateSlot(idx, { equipmentNotes: e.target.value })
                                }
                              />
                            </div>
                          ))}
                        </div>
                      );
                    })()}
                  </div>

                  <button
                    className="primary"
                    onClick={async () => {
                      const parsedPaceSec = parseMmSsOrNull(paceFloorInput, draftConfig.medical.minPaceSecPerKm);
                      const vt1Ceiling = parseValidHrBpm(
                        activeProfile.runner_config.vt1_bpm ?? draftConfig.specs.vt1CeilingBPM ?? null
                      );
                      const validVt2Bpm = parseValidHrBpm(activeProfile.runner_config.vt2_bpm ?? null);
                      const validLthrBpm = parseValidHrBpm(activeProfile.runner_config.lthr_bpm ?? null);
                      const syncedMaxHr = parseValidHrBpm(
                        activeProfile.runner_config.max_hr_bpm ?? draftConfig.specs.maxHR ?? null
                      );
                      const syncedRhr = parseValidHrBpm(
                        draftConfig.specs.restingHRBaseline ?? null
                      );
                      const validEasyCeiling = parseValidHrBpm(draftConfig.medical.easyHRCeilingBPM ?? null);
                      const sanitizeZonePair = (
                        pair: [number, number] | null | undefined
                      ): [number, number] | null => {
                        if (!pair) return null;
                        const lo = parseValidHrBpm(pair[0]);
                        const hi = parseValidHrBpm(pair[1]);
                        return lo !== null && hi !== null && lo <= hi ? [lo, hi] : null;
                      };

                      const nextDiscipline: TrainingDiscipline =
                        activeProfile.athlete_type === "hyrox"
                          ? "hyrox"
                          : activeProfile.athlete_type === "hybrid_both"
                          ? "hybrid"
                          : "running";
                      const parsedDistRaw = raceDistanceInput.trim()
                        ? Number(raceDistanceInput.replace(",", "."))
                        : null;
                      const resolvedDistKm =
                        parsedDistRaw && Number.isFinite(parsedDistRaw) && parsedDistRaw > 0
                          ? parsedDistRaw
                          : presetDistanceKm(distancePreset);
                      const trimmedRaceName = (draftConfig.objective.raceName ?? "").trim();
                      const updatedConfig: AthleteConfig = {
                        ...draftConfig,
                        discipline: nextDiscipline,
                        objective: {
                          ...draftConfig.objective,
                          raceName: trimmedRaceName || null,
                          raceDistanceKm: resolvedDistKm,
                        },
                        specs: {
                          ...draftConfig.specs,
                          weightKg:
                            isGarminWeightLocked && latestGarminWeight
                              ? latestGarminWeight.weight_kg
                              : draftConfig.specs.weightKg,
                          weightBaselineConfirmed: Boolean(
                            (isGarminWeightLocked && latestGarminWeight
                              ? latestGarminWeight.weight_kg
                              : draftConfig.specs.weightKg) ?? 0 > 0
                          ),
                          vt1CeilingBPM: vt1Ceiling,
                          maxHR: syncedMaxHr,
                          restingHRBaseline: syncedRhr,
                        },
                        medical: {
                          ...draftConfig.medical,
                          easyHRCeilingBPM: validEasyCeiling,
                          minPaceSecPerKm: parsedPaceSec,
                        },
                        availability: {
                          ...draftConfig.availability,
                          crossTrainingProfile: draftConfig.availability.crossTrainingProfile ?? [],
                        },
                      };
                      const updatedProfile: UserProfile = {
                        ...activeProfile,
                        runner_config: {
                          ...activeProfile.runner_config,
                          hr_first_governor: updatedConfig.medical.enforceEasyHRCeiling,
                          pace_floor_sec_per_km: parsedPaceSec,
                          vt1_bpm: vt1Ceiling,
                          vt2_bpm: validVt2Bpm,
                          lthr_bpm: validLthrBpm,
                          z2_range_bpm: sanitizeZonePair(activeProfile.runner_config.z2_range_bpm),
                          z3_range_bpm: sanitizeZonePair(activeProfile.runner_config.z3_range_bpm),
                          vt1_pace_sec_per_km: parseMmSsOrNull(
                            vt1PaceInput,
                            activeProfile.runner_config.vt1_pace_sec_per_km ?? null
                          ),
                          vt2_pace_sec_per_km: parseMmSsOrNull(
                            vt2PaceInput,
                            activeProfile.runner_config.vt2_pace_sec_per_km ?? null
                          ),
                          max_hr_bpm: syncedMaxHr,
                          resting_hr_bpm: syncedRhr,
                        },
                        hyrox_config: {
                          ...activeProfile.hyrox_config,
                          target_total_time_sec: parseHmsOrNull(
                            hyroxTargetTimeInput,
                            activeProfile.hyrox_config.target_total_time_sec ?? null
                          ),
                          fresh_1km_pace_sec: parseMmSsOrNull(
                            fresh1kmInput,
                            activeProfile.hyrox_config.fresh_1km_pace_sec ?? null
                          ),
                          compromised_1km_target_sec: parseMmSsOrNull(
                            compromised1kmInput,
                            activeProfile.hyrox_config.compromised_1km_target_sec ?? null
                          ),
                        },
                      };
                      await invoke("save_athlete_config", { config: updatedConfig });
                      await invoke("save_user_profile", { profile: updatedProfile });
                      setStatusMsg("Profile, thresholds & guardrails saved.");
                      await reload();
                    }}
                  >
                    Save Profile
                  </button>
                  {statusMsg && <span className="muted" style={{ marginLeft: 12 }}>{statusMsg}</span>}
                </div>
              );
            })()}

            {!isMobilePlatform && (
              <div className="card">
                <div className="card-header">
                  <div>
                    <h3>App Updates</h3>
                    <div className="muted">Installed version: v{appVersion}</div>
                  </div>
                  <button
                    className="secondary"
                    style={{ display: "flex", alignItems: "center", gap: 6 }}
                    disabled={updateChecking || updateInstalling}
                    onClick={() => void runUpdateCheck(false)}
                  >
                    <RefreshCw size={14} />
                    {updateChecking ? "Checking…" : "Check for Updates"}
                  </button>
                </div>
                {updateStatus && (
                  <div className="muted" style={{ marginBottom: 10 }}>
                    Status: <strong>{updateStatus}</strong>
                  </div>
                )}
                {availableUpdate && (
                  <div
                    style={{
                      padding: 12,
                      borderRadius: 8,
                      border: "1px solid var(--border)",
                      background: "var(--bg)",
                    }}
                  >
                    <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center", gap: 12 }}>
                      <div>
                        <strong>1Hz v{availableUpdate.version}</strong>
                        {availableUpdate.body && (
                          <div className="muted" style={{ fontSize: 12, marginTop: 4, whiteSpace: "pre-wrap" }}>
                            {availableUpdate.body}
                          </div>
                        )}
                      </div>
                      {updateReadyToRestart ? (
                        <button className="primary" onClick={() => void handleRelaunchApp()}>
                          Restart Now
                        </button>
                      ) : (
                        <button
                          className="primary"
                          style={{ display: "flex", alignItems: "center", gap: 6, flexShrink: 0 }}
                          disabled={updateInstalling}
                          onClick={() => void handleInstallUpdate()}
                        >
                          <Download size={14} />
                          {updateInstalling ? "Installing…" : "Download & Install"}
                        </button>
                      )}
                    </div>
                    {updateProgress && (
                      <div style={{ marginTop: 10 }}>
                        <div
                          style={{
                            height: 8,
                            borderRadius: 999,
                            background: "var(--border)",
                            overflow: "hidden",
                          }}
                        >
                          <div
                            style={{
                              height: "100%",
                              width: `${
                                updateProgress.total && updateProgress.total > 0
                                  ? Math.min(100, Math.round((updateProgress.downloaded / updateProgress.total) * 100))
                                  : 100
                              }%`,
                              background: "var(--accent)",
                              transition: "width 120ms ease",
                            }}
                          />
                        </div>
                        <div className="muted" style={{ fontSize: 12, marginTop: 4 }}>
                          {(updateProgress.downloaded / (1024 * 1024)).toFixed(2)} MB
                          {updateProgress.total
                            ? ` / ${(updateProgress.total / (1024 * 1024)).toFixed(2)} MB (${Math.min(
                                100,
                                Math.round((updateProgress.downloaded / updateProgress.total) * 100)
                              )}%)`
                            : ""}
                        </div>
                      </div>
                    )}
                  </div>
                )}
              </div>
            )}

            <div className="card settings-card-wide" style={{ borderColor: "rgba(224, 108, 117, 0.45)" }}>
              <h3 style={{ color: "var(--red)" }}>Danger Zone · Clean-Slate Reset</h3>
              <p className="muted" style={{ marginTop: 4, marginBottom: 12 }}>
                Deletes your local SQLite database, cached Garmin/Gemini credentials, Coach Markdown/JSON files, and restarts Onboarding from Step 1.
              </p>
              {!confirmCleanSlate ? (
                <button
                  type="button"
                  className="secondary"
                  style={{ borderColor: "var(--red)", color: "var(--red)" }}
                  onClick={() => setConfirmCleanSlate(true)}
                >
                  <Trash2 size={14} style={{ marginRight: 6, verticalAlign: "middle" }} />
                  Clean-Slate Reset…
                </button>
              ) : (
                <div style={{ display: "flex", alignItems: "center", gap: 10, flexWrap: "wrap" }}>
                  <span style={{ color: "var(--red)", fontSize: 13, fontWeight: 600 }}>
                    Confirm deleting all local data and restarting Onboarding Step 1?
                  </span>
                  <button
                    type="button"
                    className="primary"
                    style={{ background: "var(--red)", borderColor: "var(--red)", color: "#fff" }}
                    disabled={cleanSlateBusy}
                    onClick={async () => {
                      setCleanSlateBusy(true);
                      try {
                        await invoke("clean_slate_reset");
                        try {
                          localStorage.clear();
                          sessionStorage.clear();
                        } catch {
                          // ignore storage restrictions
                        }
                        setMessages([]);
                        clearChatHistoryAll();
                        setSelectedActivity(null);
                        setDraftConfig(null);
                        setDraftProfile(null);
                        setDistancePreset("none");
                        setRaceDistanceInput("");
                        setCoachError(null);
                        setStatusMsg(null);
                        setConfirmCleanSlate(false);
                        setBriefing(null);
                        setBriefingError(null);
                        setAnalyticsData(null);
                        setRecordsData(null);
                        setExplorerData(null);
                        setGearData(null);
                        setBackfillStatus(null);
                        autoBackfillTriggeredRef.current = false;
                        setSleepTake(null);
                        setHrvTake(null);
                        setIntervalsKeyInput("");
                        setIntervalsStatus(null);
                        briefingAttemptedRef.current = null;
                        bbRefreshAttemptedRef.current = null;
                        applyThemeMode("system");
                        setOnboardingKey((k) => k + 1);
                        await reload();
                        setShowOnboarding(true);
                      } catch (err) {
                        setStatusMsg(`Reset failed: ${err instanceof Error ? err.message : String(err)}`);
                      } finally {
                        setCleanSlateBusy(false);
                      }
                    }}
                  >
                    {cleanSlateBusy ? "Resetting…" : "Confirm Reset & Erase All Local Data"}
                  </button>
                  <button
                    type="button"
                    className="secondary"
                    disabled={cleanSlateBusy}
                    onClick={() => setConfirmCleanSlate(false)}
                  >
                    Cancel
                  </button>
                </div>
              )}
            </div>

            <div className="muted" style={{ fontSize: 12, textAlign: "center", gridColumn: "1 / -1", paddingTop: 4 }}>
              1Hz v{appVersion} · © 2026 A750LABS. Based on Splits by Bytefabrika.
            </div>
          </div>
        )}
      </main>
      <nav className="mobile-bottom-nav" aria-label="Mobile Navigation">
        <button
          type="button"
          className={`mobile-nav-btn ${tab === "today" ? "active" : ""}`}
          onClick={() => setTab("today")}
        >
          <Sun size={18} />
          <span>Today</span>
        </button>
        <button
          type="button"
          className={`mobile-nav-btn ${tab === "calendar" ? "active" : ""}`}
          onClick={() => setTab("calendar")}
        >
          <Calendar size={18} />
          <span>Calendar</span>
        </button>
        <button
          type="button"
          className={`mobile-nav-btn ${tab === "activities" ? "active" : ""}`}
          onClick={() => {
            setSelectedActivity(null);
            setTab("activities");
          }}
        >
          <Activity size={18} />
          <span>Activities</span>
        </button>
        <button
          type="button"
          className={`mobile-nav-btn ${INSIGHTS_TAB_SET.has(tab) ? "active" : ""}`}
          onClick={() => setTab(lastInsightsTab)}
        >
          <TrendingUp size={18} />
          <span>Insights</span>
        </button>
        <button
          type="button"
          className={`mobile-nav-btn ${tab === "coach" ? "active" : ""}`}
          onClick={() => setTab("coach")}
        >
          <MessageSquare size={18} />
          <span>Coach</span>
        </button>
      </nav>
      {layoutTier === "compact" && showUtilityMenu && (
        <div
          className="utility-sheet-backdrop"
          onClick={() => setShowUtilityMenu(false)}
        >
          <div
            className="utility-sheet"
            role="dialog"
            aria-modal="true"
            aria-label="Utility Menu"
            onClick={(e) => e.stopPropagation()}
          >
            <div className="utility-sheet-handle" aria-hidden="true" />
            <div className="utility-sheet-header">
              <strong>More</strong>
              <button
                type="button"
                className="secondary utility-sheet-close"
                aria-label="Close Utility Menu"
                onClick={() => setShowUtilityMenu(false)}
              >
                <X size={16} />
              </button>
            </div>
            <div className="utility-sheet-list">
              <button
                type="button"
                className={`utility-sheet-item ${tab === "gear" ? "active" : ""}`}
                onClick={() => {
                  setSelectedActivity(null);
                  setTab("gear");
                  setShowUtilityMenu(false);
                }}
              >
                <span className="utility-sheet-icon">
                  <Footprints size={18} />
                </span>
                <span className="utility-sheet-copy">
                  <span className="utility-sheet-label-row">
                    <strong>Gear</strong>
                    {gearPendingNamingCount > 0 ? (
                      <span className="utility-sheet-badge amber">
                        {gearPendingNamingCount} pending
                      </span>
                    ) : gearAlertCount > 0 ? (
                      <span className="utility-sheet-badge red">
                        {gearAlertCount} {gearAlertCount === 1 ? "alert" : "alerts"}
                      </span>
                    ) : null}
                  </span>
                  <span className="utility-sheet-sub">Shoes, mileage &amp; retirement alerts</span>
                </span>
                <ChevronRight size={16} className="utility-sheet-chevron" />
              </button>
              <button
                type="button"
                className={`utility-sheet-item ${tab === "explorer" ? "active" : ""}`}
                onClick={() => {
                  setSelectedActivity(null);
                  setTab("explorer");
                  setShowUtilityMenu(false);
                }}
              >
                <span className="utility-sheet-icon">
                  <Compass size={18} />
                </span>
                <span className="utility-sheet-copy">
                  <strong>Explorer</strong>
                  <span className="utility-sheet-sub">Activity heatmaps &amp; territory</span>
                </span>
                <ChevronRight size={16} className="utility-sheet-chevron" />
              </button>
              <button
                type="button"
                className={`utility-sheet-item ${tab === "settings" ? "active" : ""}`}
                onClick={() => {
                  setSelectedActivity(null);
                  setTab("settings");
                  setShowUtilityMenu(false);
                }}
              >
                <span className="utility-sheet-icon">
                  <Settings size={18} />
                </span>
                <span className="utility-sheet-copy">
                  <strong>Settings</strong>
                  <span className="utility-sheet-sub">Sync, API keys &amp; preferences</span>
                </span>
                <ChevronRight size={16} className="utility-sheet-chevron" />
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}

function WeeklyVolumeChart({ bars }: { bars: { label: string; km: number; runs: number }[] }) {
  const maxKm = Math.max(5, ...bars.map((b) => b.km));
  return (
    <svg viewBox="0 0 560 120" style={{ width: "100%", height: 120 }}>
      {bars.map((b, idx) => {
        const barW = 48;
        const x = 16 + idx * 78;
        const h = Math.round((b.km / maxKm) * 72);
        const y = 86 - h;
        return (
          <g key={idx}>
            <rect x={x} y={y} width={barW} height={Math.max(2, h)} rx={6} fill="var(--accent)" opacity={0.85} />
            <text x={x + barW / 2} y={y - 5} textAnchor="middle" fontSize="10" fill="var(--muted)">
              {b.km > 0 ? b.km.toFixed(1) : ""}
            </text>
            <text x={x + barW / 2} y={106} textAnchor="middle" fontSize="11" fill="var(--muted)">
              {b.label}
            </text>
          </g>
        );
      })}
    </svg>
  );
}

function sanitizeFilenamePart(raw: string): string {
  const cleaned = raw.trim().replace(/[^a-zA-Z0-9._-]+/g, "_").replace(/^_+|_+$/g, "");
  return cleaned || "NA";
}

function parseOptionalNum(raw: string): number | null {
  const n = Number(raw);
  return raw.trim() !== "" && Number.isFinite(n) ? n : null;
}

function formatMmSsOptional(sec?: number | null): string {
  if (!sec || !Number.isFinite(sec) || sec <= 0) return "";
  const total = Math.round(sec);
  return `${Math.floor(total / 60)}:${String(total % 60).padStart(2, "0")}`;
}

function parseMmSsOrNull(raw: string, fallback: number | null): number | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  const parts = trimmed.split(":");
  if (parts.length !== 2) return fallback;
  const m = Number(parts[0]);
  const s = Number(parts[1]);
  if (!Number.isFinite(m) || !Number.isFinite(s) || m < 0 || s < 0 || s >= 60) {
    return fallback;
  }
  const total = Math.round(m * 60 + s);
  return total > 0 ? total : null;
}

function parseHmsOrNull(raw: string, fallback: number | null): number | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  const parts = trimmed.split(":").map((p) => Number(p));
  if (parts.some((n) => !Number.isFinite(n) || n < 0)) return fallback;
  if (parts.length === 3) {
    return Math.round(parts[0] * 3600 + parts[1] * 60 + parts[2]);
  }
  if (parts.length === 2) {
    return Math.round(parts[0] * 60 + parts[1]);
  }
  return fallback;
}

function parseRatingOrZero(raw: string): number {
  const n = Number(raw);
  if (raw.trim() === "" || !Number.isFinite(n)) return 0;
  return Math.max(0, Math.min(10, Math.round(n)));
}

function ActivityDetailView({
  detail,
  hyroxEnabled,
  hasGeminiKey,
  vt1Bpm,
  swimHrOffsetBpm,
  reloadingFit,
  onBack,
  onAnalyze,
  onRefreshFit,
  onToggleHyrox,
  onActivityUpdated,
}: {
  detail: ActivityDetailPayload;
  hyroxEnabled: boolean;
  hasGeminiKey: boolean;
  vt1Bpm?: number | null;
  swimHrOffsetBpm?: number | null;
  reloadingFit: boolean;
  onBack: () => void;
  onAnalyze: () => void;
  onRefreshFit: () => Promise<void>;
  onToggleHyrox: (isHyrox: boolean) => Promise<void>;
  onActivityUpdated: (updated: ActivityRecord) => Promise<void>;
}) {
  const a = detail.activity;
  const track = detail.track;
  const forensic = track?.forensic_telemetry ?? null;
  const sportFamily = classifySportFamily(a.type_key);
  const waterSport = isWaterSport(a.type_key);
  const isSwimming = sportFamily === "swimming";
  const isOpenWaterSwim = a.type_key.toLowerCase().includes("open_water");
  const isCycling = sportFamily === "cycling";
  const isStrengthOrNoGps =
    sportFamily === "strength_hiit" || (sportFamily === "other_cardio" && a.distance_m < 100);
  const km = a.distance_m / 1000;
  const durSec = a.moving_duration_sec > 0 ? a.moving_duration_sec : a.duration_sec;
  const avgPace = km > 0.1 && a.moving_duration_sec > 0 ? a.moving_duration_sec / km : null;
  const swimSummary = track?.swim_summary ?? null;
  const swimLengths = track?.swim_lengths ?? [];
  const showFitUpgradeNotice =
    Boolean(detail.track_fetch_error) ||
    (isSwimming && !isOpenWaterSwim && ((track?.parser_version ?? 0) < 3 || swimLengths.length === 0));
  const swimAvgPace100 =
    swimSummary?.avg_pace_sec_per_100m ??
    (a.distance_m > 20 && durSec > 0 ? durSec / (a.distance_m / 100) : null);
  const cyclingAvgSpeedKmh =
    km > 0.05 && durSec > 0
      ? km / (durSec / 3600)
      : forensic?.sport_summary?.avg_speed_kmh ?? null;
  const isHyroxActive = Boolean(a.is_hyrox ?? track?.hyrox_dissection?.is_hyrox_sim);
  const [halfSim, setHalfSim] = useState(false);

  const [rpe, setRpe] = useState<number | null>(a.post_run_context?.rpe ?? null);
  const [sessionFeel, setSessionFeel] = useState<SessionFeel | null>(
    a.post_run_context?.session_feel ?? null
  );
  const [techniqueNotes, setTechniqueNotes] = useState(
    a.post_run_context?.technique_notes ?? ""
  );

  const [shoeModel, setShoeModel] = useState(
    a.post_run_context?.shoe_model || a.shoe_name || ""
  );
  const [shoeSize, setShoeSize] = useState(a.post_run_context?.shoe_size ?? "");
  const [preWeight, setPreWeight] = useState(
    a.post_run_context?.pre_run_weight_kg != null ? String(a.post_run_context.pre_run_weight_kg) : ""
  );
  const [postWeight, setPostWeight] = useState(
    a.post_run_context?.post_run_weight_kg != null ? String(a.post_run_context.post_run_weight_kg) : ""
  );
  const [fluidMl, setFluidMl] = useState(
    a.post_run_context?.fluid_consumed_ml != null ? String(a.post_run_context.fluid_consumed_ml) : ""
  );
  const [fluidIntakeConfirmed, setFluidIntakeConfirmed] = useState(
    Boolean(a.post_run_context?.fluid_intake_confirmed)
  );
  const [tempeChoice, setTempeChoice] = useState<"unconfirmed" | "yes" | "no">(
    a.post_run_context?.tempe_sensor_used === true
      ? "yes"
      : a.post_run_context?.tempe_sensor_used === false
        ? "no"
        : "unconfirmed"
  );
  const [initialPreWeight, setInitialPreWeight] = useState(
    a.post_run_context?.pre_run_weight_kg != null ? String(a.post_run_context.pre_run_weight_kg) : ""
  );
  const [initialPostWeight, setInitialPostWeight] = useState(
    a.post_run_context?.post_run_weight_kg != null ? String(a.post_run_context.post_run_weight_kg) : ""
  );
  const [leftAchilles, setLeftAchilles] = useState(
    String(a.post_run_context?.orthopedic?.left_achilles ?? 0)
  );
  const [lumbarSciatica, setLumbarSciatica] = useState(
    String(a.post_run_context?.orthopedic?.lumbar_sciatica ?? 0)
  );
  const [rightAnkle, setRightAnkle] = useState(
    String(a.post_run_context?.orthopedic?.right_ankle ?? 0)
  );
  const [calvesSoleus, setCalvesSoleus] = useState(
    String(a.post_run_context?.orthopedic?.calves_soleus ?? 0)
  );
  const [savingContext, setSavingContext] = useState(false);
  const [refreshingMeta, setRefreshingMeta] = useState(false);
  const [contextNotice, setContextNotice] = useState<string | null>(null);
  const [metaNotice, setMetaNotice] = useState<string | null>(null);
  const [csvNotice, setCsvNotice] = useState<string | null>(null);
  const [activityTake, setActivityTake] = useState<DailyBriefingRecord | null>(null);
  const [activityTakeBusy, setActivityTakeBusy] = useState(false);
  const [activityTakeError, setActivityTakeError] = useState<string | null>(null);
  const activityTakeReqIdRef = useRef(0);

  const isHistoricalTake = useMemo(() => {
    const startMs = Date.parse(a.start_iso);
    if (Number.isNaN(startMs)) return false;
    return Date.now() - startMs > 7 * 86_400_000;
  }, [a.start_iso]);

  useEffect(() => {
    const reqId = ++activityTakeReqIdRef.current;
    let cancelled = false;
    setActivityTake(null);
    setActivityTakeError(null);
    if (hasGeminiKey) {
      setActivityTakeBusy(true);
    }
    void invoke<DailyBriefingRecord>("get_or_generate_activity_take", {
      garminId: a.garmin_id,
      forceRefresh: false,
    })
      .then((res) => {
        if (!cancelled && reqId === activityTakeReqIdRef.current) {
          setActivityTake(res);
        }
      })
      .catch((err) => {
        if (!cancelled && reqId === activityTakeReqIdRef.current && hasGeminiKey) {
          setActivityTakeError(err instanceof Error ? err.message : String(err));
        }
      })
      .finally(() => {
        if (!cancelled && reqId === activityTakeReqIdRef.current) {
          setActivityTakeBusy(false);
        }
      });
    return () => {
      cancelled = true;
    };
  }, [a.garmin_id, hasGeminiKey]);

  async function handleRegenerateActivityTake() {
    if (activityTakeBusy) return;
    const reqId = ++activityTakeReqIdRef.current;
    setActivityTakeBusy(true);
    setActivityTakeError(null);
    try {
      const fresh = await invoke<DailyBriefingRecord>("get_or_generate_activity_take", {
        garminId: a.garmin_id,
        forceRefresh: true,
      });
      if (reqId === activityTakeReqIdRef.current) {
        setActivityTake(fresh);
      }
    } catch (err) {
      if (reqId === activityTakeReqIdRef.current) {
        setActivityTakeError(err instanceof Error ? err.message : String(err));
      }
    } finally {
      if (reqId === activityTakeReqIdRef.current) {
        setActivityTakeBusy(false);
      }
    }
  }

  useEffect(() => {
    const ctx = a.post_run_context;
    const preStr = ctx?.pre_run_weight_kg != null ? String(ctx.pre_run_weight_kg) : "";
    const postStr = ctx?.post_run_weight_kg != null ? String(ctx.post_run_weight_kg) : "";
    setShoeModel(ctx?.shoe_model || a.shoe_name || "");
    setShoeSize(ctx?.shoe_size ?? "");
    setPreWeight(preStr);
    setPostWeight(postStr);
    setInitialPreWeight(preStr);
    setInitialPostWeight(postStr);
    setFluidMl(ctx?.fluid_consumed_ml != null ? String(ctx.fluid_consumed_ml) : "");
    setFluidIntakeConfirmed(Boolean(ctx?.fluid_intake_confirmed));
    setTempeChoice(
      ctx?.tempe_sensor_used === true ? "yes" : ctx?.tempe_sensor_used === false ? "no" : "unconfirmed"
    );
    setLeftAchilles(String(ctx?.orthopedic?.left_achilles ?? 0));
    setLumbarSciatica(String(ctx?.orthopedic?.lumbar_sciatica ?? 0));
    setRightAnkle(String(ctx?.orthopedic?.right_ankle ?? 0));
    setCalvesSoleus(String(ctx?.orthopedic?.calves_soleus ?? 0));
    setRpe(ctx?.rpe ?? null);
    setSessionFeel(ctx?.session_feel ?? null);
    setTechniqueNotes(ctx?.technique_notes ?? "");
    setContextNotice(null);
    setMetaNotice(null);
    setCsvNotice(null);
  }, [a.garmin_id]);

  async function handleRefreshMetadata() {
    setRefreshingMeta(true);
    setMetaNotice(null);
    try {
      const updated = await invoke<ActivityRecord>("refresh_activity_metadata", {
        activityId: a.garmin_id,
      });
      await onActivityUpdated(updated);
      setMetaNotice("Metadata refreshed from Garmin Connect");
    } catch (err) {
      setMetaNotice(`Refresh failed: ${err instanceof Error ? err.message : String(err)}`);
    } finally {
      setRefreshingMeta(false);
    }
  }

  const preNum = parseOptionalNum(preWeight);
  const postNum = parseOptionalNum(postWeight);
  const fluidNum = Math.max(0, parseOptionalNum(fluidMl) ?? 0);
  const rawProvisionalLoss =
    preNum != null && postNum != null && preNum > 0 && postNum > 0
      ? preNum - postNum
      : null;
  const liveProvisionalLossKg =
    rawProvisionalLoss != null && rawProvisionalLoss >= 0 ? rawProvisionalLoss : null;
  const rawFinalLoss =
    fluidIntakeConfirmed && rawProvisionalLoss != null
      ? rawProvisionalLoss + fluidNum / 1000
      : null;
  const liveFinalLossKg =
    rawFinalLoss != null && rawFinalLoss >= 0 ? rawFinalLoss : null;
  const durHours = durSec / 3600;
  const liveProvisionalSweatRateLHr =
    liveProvisionalLossKg != null && durSec > 60 ? liveProvisionalLossKg / durHours : null;
  const liveFinalSweatRateLHr =
    liveFinalLossKg != null && durSec > 60 ? liveFinalLossKg / durHours : null;

  const formatOffsetMin = (mins: number) => (mins >= 0 ? `+${mins} min` : `${mins} min`);
  const preOffsetMin = a.post_run_context?.pre_weigh_in_offset_min ?? null;
  const postOffsetMin = a.post_run_context?.post_weigh_in_offset_min ?? null;
  const pairingOffsetLabel =
    preOffsetMin != null && postOffsetMin != null
      ? `Pre: ${formatOffsetMin(preOffsetMin)} · Post: ${formatOffsetMin(postOffsetMin)}`
      : null;

  const baseTempSource = track?.temp_source ?? forensic?.temp_source ?? a.fit_temp_source ?? "watch_internal";
  const effectiveTempSource =
    baseTempSource === "garmin_tempe_fit"
      ? "garmin_tempe_fit"
      : tempeChoice === "yes"
        ? "user_confirmed_tempe"
        : "watch_internal";

  async function handleExport1HzCsv() {
    const datePart = a.start_iso.slice(0, 10);
    const namePart = sanitizeFilenamePart(a.name || a.type_key);
    const distPart = `${km.toFixed(2)}km`;
    const bpmPart = a.average_hr ? `${Math.round(a.average_hr)}bpm` : "NoHR";
    const shoeLabel = [shoeModel.trim(), shoeSize.trim()].filter(Boolean).join("_");
    const shoePart = sanitizeFilenamePart(shoeLabel || a.shoe_name || "NoShoe");
    const defaultName = `${datePart}_${namePart}_${distPart}_${bpmPart}_${shoePart}.csv`;
    const targetPath = await save({
      defaultPath: defaultName,
      filters: [{ name: "CSV", extensions: ["csv"] }],
    });
    if (!targetPath) return;
    try {
      const count = await invoke<number>("export_1hz_csv", {
        activityId: a.garmin_id,
        targetPath,
      });
      setCsvNotice(`Exported ${count} 1Hz rows`);
    } catch (err) {
      setCsvNotice(`CSV error: ${err instanceof Error ? err.message : String(err)}`);
    }
  }

  async function handleSavePostRunContext() {
    setSavingContext(true);
    setContextNotice(null);
    try {
      const preEdited = Boolean(a.post_run_context?.pre_weight_manually_edited) || preWeight !== initialPreWeight;
      const postEdited = Boolean(a.post_run_context?.post_weight_manually_edited) || postWeight !== initialPostWeight;
      const existingWs = a.post_run_context?.weight_source ?? null;
      const nextWs = (preEdited || postEdited) ? "manual" : existingWs ?? (preNum != null ? "manual" : null);
      const tempeUsed = tempeChoice === "yes" ? true : tempeChoice === "no" ? false : null;
      const payload: PostRunContext = {
        shoe_model: shoeModel.trim(),
        shoe_size: shoeSize.trim(),
        pre_run_weight_kg: preNum,
        post_run_weight_kg: postNum,
        fluid_consumed_ml: parseOptionalNum(fluidMl),
        net_fluid_deficit_kg: null,
        net_sweat_rate_l_hr: null,
        pre_weight_manually_edited: preEdited,
        post_weight_manually_edited: postEdited,
        fluid_intake_confirmed: fluidIntakeConfirmed,
        weight_source: nextWs,
        tempe_sensor_used: tempeUsed,
        pre_weigh_in_offset_min: preEdited ? null : (a.post_run_context?.pre_weigh_in_offset_min ?? null),
        post_weigh_in_offset_min: postEdited ? null : (a.post_run_context?.post_weigh_in_offset_min ?? null),
        orthopedic: {
          left_achilles: parseRatingOrZero(leftAchilles),
          lumbar_sciatica: parseRatingOrZero(lumbarSciatica),
          right_ankle: parseRatingOrZero(rightAnkle),
          calves_soleus: parseRatingOrZero(calvesSoleus),
        },
      };
      const updated = await invoke<ActivityRecord>("save_activity_post_run_context", {
        activityId: a.garmin_id,
        context: payload,
      });
      await onActivityUpdated(updated);
      setContextNotice("Saved post-run context & sweat metrics");
    } catch (err) {
      setContextNotice(`Save error: ${err instanceof Error ? err.message : String(err)}`);
    } finally {
      setSavingContext(false);
    }
  }

  async function handleSaveFeelMatrix() {
    setSavingContext(true);
    setContextNotice(null);
    try {
      const payload: PostRunContext = {
        shoe_model: "",
        shoe_size: "",
        pre_run_weight_kg: null,
        post_run_weight_kg: null,
        fluid_consumed_ml: null,
        net_fluid_deficit_kg: null,
        net_sweat_rate_l_hr: null,
        pre_weight_manually_edited: false,
        post_weight_manually_edited: false,
        fluid_intake_confirmed: false,
        weight_source: null,
        tempe_sensor_used: null,
        pre_weigh_in_offset_min: null,
        post_weigh_in_offset_min: null,
        orthopedic: {
          left_achilles: 0,
          lumbar_sciatica: 0,
          right_ankle: 0,
          calves_soleus: 0,
        },
        rpe,
        session_feel: sessionFeel,
        technique_notes: techniqueNotes.trim() || null,
      };
      const updated = await invoke<ActivityRecord>("save_activity_post_run_context", {
        activityId: a.garmin_id,
        context: payload,
      });
      await onActivityUpdated(updated);
      setContextNotice("Saved session feel matrix");
    } catch (err) {
      setContextNotice(`Save error: ${err instanceof Error ? err.message : String(err)}`);
    } finally {
      setSavingContext(false);
    }
  }

  const HYROX_STATION_LABELS = [
    "1000m SkiErg",
    "50m Sled Push",
    "50m Sled Pull",
    "80m Burpee Broad Jumps",
    "1000m Row",
    "200m Farmers Carry",
    "100m Sandbag Lunges",
    "100 Wall Balls",
  ];
  const roundCount = halfSim ? 4 : 8;

  return (
    <>
      <div className="card">
        <div className="card-header activity-detail-header">
          <button
            className="secondary activity-btn-back"
            style={{ display: "flex", alignItems: "center", gap: 6 }}
            onClick={onBack}
          >
            <ArrowLeft size={14} /> Back
          </button>
          <div className="activity-detail-right-actions">
            {csvNotice && <span className="pill activity-detail-notice">{csvNotice}</span>}
            {metaNotice && <span className="pill green activity-detail-notice">{metaNotice}</span>}
            <button
              className="secondary activity-btn-refresh"
              style={{ display: "flex", alignItems: "center", gap: 6 }}
              disabled={refreshingMeta}
              onClick={() => void handleRefreshMetadata()}
            >
              <RefreshCw size={14} /> {refreshingMeta ? "Refreshing…" : "Refresh Metadata"}
            </button>
            <button
              className="secondary activity-btn-csv"
              style={{ display: "flex", alignItems: "center", gap: 6 }}
              onClick={() => void handleExport1HzCsv()}
            >
              <Download size={14} /> Export 1Hz CSV
            </button>
            {hyroxEnabled && !waterSport && (
              <button
                className={`${isHyroxActive ? "primary" : "secondary"} activity-btn-hyrox`}
                onClick={() => void onToggleHyrox(!isHyroxActive)}
              >
                {isHyroxActive ? "HYROX / Hybrid Sim ✓" : "Mark as HYROX / Hybrid Sim"}
              </button>
            )}
            <button
              className="primary activity-btn-analyze"
              style={{ display: "flex", alignItems: "center", gap: 6 }}
              onClick={onAnalyze}
            >
              <Sparkles size={14} /> Analyze in Coach
            </button>
          </div>
        </div>
        <h2 style={{ margin: "4px 0" }}>{a.name || a.type_key}</h2>
        <div className="muted" style={{ marginBottom: 14 }}>
          {a.start_iso.slice(0, 10)} · {a.type_key}
        </div>
        {a.garmin_notes && a.garmin_notes.trim().length > 0 && (
          <div
            style={{
              marginBottom: 14,
              padding: "10px 12px",
              borderRadius: 8,
              border: "1px solid var(--accent-border)",
              background: "var(--accent-soft-bg)",
            }}
          >
            <div style={{ fontSize: 12, fontWeight: 700, color: "var(--accent-primary)", marginBottom: 4 }}>
              Garmin Connect Notes
            </div>
            <div style={{ fontSize: 13.5, lineHeight: 1.5, whiteSpace: "pre-wrap", overflowWrap: "anywhere" }}>
              {a.garmin_notes.trim()}
            </div>
          </div>
        )}
        {hyroxEnabled && track?.hyrox_dissection && (
          <div
            style={{
              marginBottom: 14,
              padding: 12,
              borderRadius: 8,
              border: "1px solid var(--border)",
              background: "var(--bg)",
            }}
          >
            <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center", marginBottom: 6 }}>
              <strong>HYROX FIT Lap Dissector</strong>
              <span className="pill green">
                {track.hyrox_dissection.run_splits.length} runs · {track.hyrox_dissection.station_splits.length} stations
                {track.hyrox_dissection.roxzone_transitions.length > 0
                  ? ` · ${track.hyrox_dissection.roxzone_transitions.length} roxzone`
                  : ""}
              </span>
            </div>
            <div className="muted" style={{ fontSize: 13 }}>
              Clean Run Pace: <strong>{formatPace(track.hyrox_dissection.clean_run_pace_sec_per_km)}</strong>
              {" · "}Clean Aerobic Efficiency:{" "}
              <strong>{track.hyrox_dissection.clean_aerobic_efficiency?.toFixed(3) ?? "–"}</strong>
              {" · "}Compromised Decay:{" "}
              <strong>
                {track.hyrox_dissection.compromised_pace_decay_sec != null
                  ? `${track.hyrox_dissection.compromised_pace_decay_sec > 0 ? "+" : ""}${track.hyrox_dissection.compromised_pace_decay_sec.toFixed(1)} s/km`
                  : "–"}
              </strong>
            </div>
          </div>
        )}
        {hyroxEnabled && isHyroxActive && track?.hyrox_dissection && (
          <div style={{ marginBottom: 14 }}>
            <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center", marginBottom: 8 }}>
              <strong>Dual-Column {halfSim ? "4×4 Half-Sim" : "8×8"} HYROX Round Matrix</strong>
              <button className="secondary" onClick={() => setHalfSim((v) => !v)}>
                {halfSim ? "Switch to 8×8 Full" : "4×4 Half-Sim"}
              </button>
            </div>
            <div style={{ display: "grid", gridTemplateColumns: "1fr 1fr", gap: 8 }}>
              {Array.from({ length: roundCount }, (_, idx) => {
                const run = track.hyrox_dissection!.run_splits[idx];
                const station = track.hyrox_dissection!.station_splits[idx];
                const rox = track.hyrox_dissection!.roxzone_transitions[idx];
                return (
                  <div
                    key={idx}
                    style={{
                      padding: 10,
                      borderRadius: 8,
                      border: "1px solid var(--border)",
                      background: "var(--bg)",
                      fontSize: 12,
                    }}
                  >
                    <div style={{ fontWeight: 600, marginBottom: 4 }}>
                      Round {idx + 1} · {HYROX_STATION_LABELS[idx] ?? `Station ${idx + 1}`}
                    </div>
                    <div style={{ display: "flex", justifyContent: "space-between" }}>
                      <span>
                        Run {idx + 1}:{" "}
                        <strong>
                          {run ? `${formatDuration(run.moving_sec)} (${formatPace(run.pace_sec_per_km)})` : "–"}
                        </strong>
                      </span>
                      <span className="muted">{run?.avg_hr_bpm ? `${Math.round(run.avg_hr_bpm)} bpm` : ""}</span>
                    </div>
                    <div style={{ display: "flex", justifyContent: "space-between", marginTop: 2 }}>
                      <span>
                        Station: <strong>{station ? formatDuration(station.moving_sec) : "–"}</strong>
                      </span>
                      <span className="muted">
                        {rox ? `Roxzone ${formatDuration(rox.moving_sec)}` : ""}
                      </span>
                    </div>
                  </div>
                );
              })}
            </div>
          </div>
        )}
        {showFitUpgradeNotice && (
          <div
            style={{
              marginBottom: 14,
              padding: "10px 12px",
              borderRadius: 8,
              border: "1px solid var(--amber)",
              background: "rgba(245, 158, 11, 0.10)",
              display: "flex",
              justifyContent: "space-between",
              alignItems: "center",
              gap: 10,
              flexWrap: "wrap",
            }}
          >
            <div style={{ fontSize: 12.5, lineHeight: 1.45 }}>
              <strong>FIT Telemetry Notice:</strong>{" "}
              {detail.track_fetch_error
                ? detail.track_fetch_error
                : "Detailed length & 1Hz HR FIT data needs a fresh download from Garmin Connect."}
            </div>
            <button
              className="secondary"
              disabled={reloadingFit}
              onClick={() => void onRefreshFit()}
            >
              {reloadingFit ? "Re-fetching FIT…" : "Re-fetch FIT Telemetry"}
            </button>
          </div>
        )}
        <div className="grid activity-stat-grid">
          {isSwimming ? (
            <>
              <div className="card">
                <div className="muted">Distance</div>
                <div className="metric-val">{Math.round(swimSummary?.active_distance_m ?? a.distance_m)} m</div>
              </div>
              <div className="card">
                <div className="muted">Active / Total Time</div>
                <div className="metric-val">
                  {formatDuration(swimSummary?.active_time_sec ?? durSec)}
                  {swimSummary && swimSummary.rest_time_sec > 0
                    ? ` / ${formatDuration(swimSummary.active_time_sec + swimSummary.rest_time_sec)}`
                    : ""}
                </div>
              </div>
              <div className="card">
                <div className="muted">Avg Pace</div>
                <div className="metric-val">{formatSwimPace(swimAvgPace100)}</div>
              </div>
              <div className="card">
                <div className="muted">Avg / Max HR</div>
                <div className="metric-val">
                  {a.average_hr ? Math.round(a.average_hr) : swimSummary?.avg_hr_bpm ? Math.round(swimSummary.avg_hr_bpm) : "–"} /{" "}
                  {a.max_hr ? Math.round(a.max_hr) : swimSummary?.max_hr_bpm ? Math.round(swimSummary.max_hr_bpm) : "–"}
                </div>
              </div>
              <div className="card">
                <div className="muted">Avg SWOLF / Stroke Rate</div>
                <div className="metric-val">
                  {swimSummary?.avg_swolf != null ? swimSummary.avg_swolf.toFixed(1) : "–"}
                  {swimSummary?.avg_stroke_rate_spm != null
                    ? ` · ${Math.round(swimSummary.avg_stroke_rate_spm)} spm`
                    : ""}
                </div>
                {swimSummary?.primary_stroke && (
                  <span className="pill">{swimSummary.primary_stroke}</span>
                )}
              </div>
              <div className="card">
                <div className="muted">Pool · Active Lengths</div>
                <div className="metric-val">
                  {swimSummary?.pool_length_m
                    ? `${swimSummary.pool_length_m}m`
                    : isOpenWaterSwim
                      ? "Open Water"
                      : "Pool Swim"}{" "}
                  · {swimSummary ? swimSummary.active_lengths : track?.laps?.length ?? "–"}
                </div>
              </div>
            </>
          ) : isCycling ? (
            <>
              <div className="card">
                <div className="muted">Distance</div>
                <div className="metric-val">{km.toFixed(2)} km</div>
              </div>
              <div className="card">
                <div className="muted">Duration</div>
                <div className="metric-val">{formatDuration(durSec)}</div>
              </div>
              <div className="card">
                <div className="muted">Avg Speed</div>
                <div className="metric-val">
                  {cyclingAvgSpeedKmh != null ? `${cyclingAvgSpeedKmh.toFixed(1)} km/h` : "–"}
                </div>
              </div>
              <div className="card">
                <div className="muted">Avg / Max HR</div>
                <div className="metric-val">
                  {a.average_hr ? Math.round(a.average_hr) : "–"} / {a.max_hr ? Math.round(a.max_hr) : "–"}
                </div>
              </div>
              <div className="card">
                <div className="muted">Power / Cadence</div>
                <div className="metric-val">
                  {forensic?.power_w ? `${Math.round(forensic.power_w.mean)} W` : "–"} ·{" "}
                  {forensic?.cadence_spm
                    ? `${Math.round(forensic.cadence_spm.mean)} rpm`
                    : a.cadence_spm
                      ? `${Math.round(a.cadence_spm)} rpm`
                      : "–"}
                </div>
              </div>
              <div className="card">
                <div className="muted">Elevation Gain</div>
                <div className="metric-val">{Math.round(a.elevation_gain_m)} m</div>
              </div>
            </>
          ) : isStrengthOrNoGps ? (
            <>
              <div className="card">
                <div className="muted">Duration</div>
                <div className="metric-val">{formatDuration(durSec)}</div>
              </div>
              <div className="card">
                <div className="muted">Avg / Max HR</div>
                <div className="metric-val">
                  {a.average_hr ? Math.round(a.average_hr) : "–"} / {a.max_hr ? Math.round(a.max_hr) : "–"}
                </div>
              </div>
              <div className="card">
                <div className="muted">Training Load</div>
                <div className="metric-val">
                  {a.training_load != null ? Math.round(a.training_load) : "–"}
                </div>
              </div>
              <div className="card">
                <div className="muted">Calories</div>
                <div className="metric-val">
                  {track?.session_calories != null ? `${Math.round(track.session_calories)} kcal` : "–"}
                </div>
              </div>
              <div className="card">
                <div className="muted">Laps / Sets</div>
                <div className="metric-val">{track?.laps?.length ? track.laps.length : "–"}</div>
              </div>
              <div className="card">
                <div className="muted">Aerobic / Anaerobic TE</div>
                <div className="metric-val">
                  {track?.aerobic_te != null ? track.aerobic_te.toFixed(1) : "–"} /{" "}
                  {track?.anaerobic_te != null ? track.anaerobic_te.toFixed(1) : "–"}
                </div>
              </div>
            </>
          ) : (
            <>
              <div className="card">
                <div className="muted">Distance</div>
                <div className="metric-val">{km.toFixed(2)} km</div>
              </div>
              <div className="card">
                <div className="muted">Duration</div>
                <div className="metric-val">{formatDuration(a.moving_duration_sec || a.duration_sec)}</div>
              </div>
              <div className="card">
                <div className="muted">Avg Pace</div>
                <div className="metric-val">{formatPace(avgPace)}</div>
              </div>
              <div className="card">
                <div className="muted">Avg / Max HR</div>
                <div className="metric-val">
                  {a.average_hr ? Math.round(a.average_hr) : "–"} / {a.max_hr ? Math.round(a.max_hr) : "–"}
                </div>
              </div>
              <div className="card">
                <div className="muted">Cadence / Elev</div>
                <div className="metric-val">
                  {a.cadence_spm ? Math.round(a.cadence_spm) : "–"} · {Math.round(a.elevation_gain_m)}m
                </div>
              </div>
              <div className="card">
                <div className="muted">Cardiac Decoupling</div>
                <div className="metric-val">
                  {track?.decoupling_pct != null ? `${track.decoupling_pct.toFixed(1)}%` : "–"}
                </div>
                {track && sportFamily === "running" && (
                  <span className={`pill ${track.audit.compliant ? "green" : "amber"}`}>
                    {track.audit.compliant ? "Guardrails Compliant" : "Guardrail Violation"}
                  </span>
                )}
              </div>
            </>
          )}
        </div>
      </div>

      {(hasGeminiKey || activityTake) && (
        <div className="insight-card coach-take-tone">
          <div className="card-header" style={{ marginBottom: 8 }}>
            <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
              <Sparkles size={16} color="var(--accent-primary)" />
              <strong>Coach&apos;s take</strong>
              {activityTake && (
                <span className="phase-badge">{shortModelName(activityTake.model_id)}</span>
              )}
            </div>
            <div className="card-header-meta">
              <UpdatedStamp iso={activityTake?.updated_at} />
              {activityTake && <span className="card-disclaimer">Can be wrong</span>}
              {hasGeminiKey && (
                <button
                  type="button"
                  className="secondary"
                  style={{ padding: "4px 10px", fontSize: 12, display: "inline-flex", alignItems: "center", gap: 5 }}
                  disabled={activityTakeBusy}
                  onClick={() => void handleRegenerateActivityTake()}
                >
                  <RefreshCw size={12} />
                  {activityTakeBusy ? "Writing…" : "Regenerate"}
                </button>
              )}
            </div>
          </div>
          {activityTakeBusy && !activityTake && (
            <div className="muted" style={{ display: "flex", alignItems: "center", gap: 6 }}>
              <Sparkles size={14} /> Thinking…
            </div>
          )}
          {activityTake && (
            <>
              <div className="briefing-headline">{activityTake.headline}</div>
              <div className="briefing-body">
                {activityTake.body
                  .split(/\n{2,}/)
                  .map((p) => p.trim())
                  .filter(Boolean)
                  .map((para, i) => (
                    <p key={i}>{para}</p>
                  ))}
              </div>
              {activityTake.action_cue.trim() && (
                <div className="action-cue-box" style={{ marginTop: 10 }}>
                  <div className="action-cue-label">
                    {isHistoricalTake ? "Takeaway" : "Action cue"}
                  </div>
                  <div style={{ fontSize: 13.5, fontWeight: 500 }}>{activityTake.action_cue}</div>
                </div>
              )}
            </>
          )}
          {activityTakeError && (
            <div className="key-status-err" style={{ marginTop: 8 }}>
              {activityTakeError}
            </div>
          )}
        </div>
      )}

      {isSwimming && (
        <>
          {track && track.chart_points.some((p) => p.heart_rate_bpm != null && p.heart_rate_bpm > 30) && (
            <div className="card">
              <div className="card-header" style={{ marginBottom: 8 }}>
                <div>
                  <h3 style={{ margin: 0 }}>Heart Rate (bpm) over Time</h3>
                  <div className="muted" style={{ fontSize: 12 }}>
                    Tap chart to expand, zoom X-axis, or scrub 1Hz heart rate
                  </div>
                </div>
              </div>
              <FitHrTimeChart
                points={track.chart_points}
                vt1Bpm={vt1Bpm != null && swimHrOffsetBpm != null ? vt1Bpm + swimHrOffsetBpm : vt1Bpm}
                vt1Label={
                  vt1Bpm != null && swimHrOffsetBpm != null
                    ? `Swim Z2 cap (${vt1Bpm + swimHrOffsetBpm} bpm)`
                    : vt1Bpm != null
                      ? `VT1 (${vt1Bpm})`
                      : undefined
                }
              />
            </div>
          )}

          {(swimLengths.length > 0 || (track?.laps?.some((l) => l.distance_m > 0) ?? false)) && (
            <div className="card">
              <div className="card-header" style={{ marginBottom: 8 }}>
                <div>
                  <h3 style={{ margin: 0 }}>
                    {swimLengths.length > 0
                      ? "Swim Length Pace (/100m) & SWOLF"
                      : "Swim Lap Pace (/100m) & SWOLF"}
                  </h3>
                  <div className="muted" style={{ fontSize: 12 }}>
                    Active lengths highlighted; rest intervals shown muted · Tap to expand &amp; scrub
                  </div>
                </div>
              </div>
              <SwimLengthsChart lengths={swimLengths} laps={track?.laps ?? []} />
            </div>
          )}

          {(swimSummary || forensic?.hr_zones) && (
            <div className="card">
              <div className="card-header">
                <h3 style={{ margin: 0 }}>Swim Telemetry Summary</h3>
                {swimSummary?.primary_stroke && (
                  <span className="pill green">{swimSummary.primary_stroke}</span>
                )}
              </div>
              {swimSummary && (
                <div className="grid activity-stat-grid" style={{ marginBottom: forensic?.hr_zones ? 14 : 0 }}>
                  <div className="card">
                    <div className="muted">
                      {swimSummary.median_pace_sec_per_100m != null ? "Median / Avg / Best Pace" : "Best / Avg Pace"}
                    </div>
                    <div className="metric-val" style={{ fontSize: 16 }}>
                      {swimSummary.median_pace_sec_per_100m != null
                        ? `${formatSwimPace(swimSummary.median_pace_sec_per_100m)} · ${formatSwimPace(swimSummary.avg_pace_sec_per_100m)}`
                        : `${formatSwimPace(swimSummary.best_pace_sec_per_100m)} / ${formatSwimPace(swimSummary.avg_pace_sec_per_100m)}`}
                    </div>
                    {swimSummary.median_pace_sec_per_100m != null && swimSummary.best_pace_sec_per_100m != null && (
                      <span className="pill">best {formatSwimPace(swimSummary.best_pace_sec_per_100m)}</span>
                    )}
                    {(swimSummary.outlier_lengths ?? 0) > 0 && (
                      <span className="pill">{swimSummary.outlier_lengths} wall-pause outliers</span>
                    )}
                  </div>
                  <div className="card">
                    <div className="muted">1st vs 2nd Half Pace</div>
                    <div className="metric-val" style={{ fontSize: 16 }}>
                      {formatSwimPace(swimSummary.first_half_pace_sec_per_100m)} →{" "}
                      {formatSwimPace(swimSummary.second_half_pace_sec_per_100m)}
                    </div>
                    {swimSummary.pace_drift_sec_per_100m != null && (
                      <span className="pill">
                        drift {swimSummary.pace_drift_sec_per_100m > 0 ? "+" : ""}
                        {swimSummary.pace_drift_sec_per_100m.toFixed(1)}s/100m
                      </span>
                    )}
                  </div>
                  <div className="card">
                    <div className="muted">Rest Time / Lengths</div>
                    <div className="metric-val" style={{ fontSize: 16 }}>
                      {formatDuration(swimSummary.rest_time_sec)} · {swimSummary.rest_lengths} rest
                    </div>
                  </div>
                  <div className="card">
                    <div className="muted">Strokes / Length</div>
                    <div className="metric-val">
                      {swimSummary.avg_strokes_per_length != null
                        ? swimSummary.avg_strokes_per_length.toFixed(1)
                        : "–"}
                    </div>
                  </div>
                </div>
              )}
              {forensic?.hr_zones && <HrZoneBreakdownCard zones={forensic.hr_zones} />}
            </div>
          )}

          {swimLengths.length > 0 && (
            <div className="card">
              <h3>Swim Lengths ({swimLengths.length})</h3>
              <div className="table-scroll">
                <table className="swim-lengths-table">
                  <thead>
                    <tr style={{ textAlign: "left", borderBottom: "1px solid var(--border)" }}>
                      <th>#</th>
                      <th>Type</th>
                      <th>Stroke</th>
                      <th>Time</th>
                      <th>Pace (/100m)</th>
                      <th>Strokes</th>
                      <th>SWOLF</th>
                      <th>Avg HR</th>
                    </tr>
                  </thead>
                  <tbody>
                    {swimLengths.map((len) => (
                      <tr
                        key={len.length_index}
                        style={{
                          borderBottom: "1px solid var(--border)",
                          opacity: len.is_active ? 1 : 0.65,
                        }}
                      >
                        <td>{len.length_index}</td>
                        <td>
                          <span className={`pill ${len.is_outlier ? "amber" : len.is_active ? "green" : ""}`}>
                            {len.is_outlier ? "Outlier" : len.is_active ? "Active" : "Rest"}
                          </span>
                        </td>
                        <td>{len.is_active ? len.stroke_type ?? "–" : "rest"}</td>
                        <td>{formatDuration(len.is_active ? len.timer_sec : len.elapsed_sec)}</td>
                        <td>{len.is_active ? formatSwimPace(len.pace_sec_per_100m) : "–"}</td>
                        <td>{len.is_active && len.strokes != null ? len.strokes : "–"}</td>
                        <td>{len.is_active && len.swolf != null ? len.swolf.toFixed(0) : "–"}</td>
                        <td>{len.avg_hr_bpm ? `${Math.round(len.avg_hr_bpm)} bpm` : "–"}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            </div>
          )}
        </>
      )}

      {isCycling && track && track.chart_points.length > 1 && (
        <>
          <div className="card">
            <div className="card-header" style={{ marginBottom: 8 }}>
              <div>
                <h3 style={{ margin: 0 }}>
                  Heart Rate (bpm) &amp; Speed (km/h) across{" "}
                  {(track.chart_points[track.chart_points.length - 1]?.distance_m ?? 0) > 100
                    ? "Distance"
                    : "Time"}
                </h3>
                <div className="muted" style={{ fontSize: 12 }}>
                  Tap chart to expand, zoom X-axis, or scrub samples
                </div>
              </div>
            </div>
            <CyclingHrSpeedChart points={track.chart_points} vt1Bpm={vt1Bpm} />
          </div>
          <FitSecondaryChart
            points={track.chart_points}
            sportFamily="cycling"
            useTimeAxis={(track.chart_points[track.chart_points.length - 1]?.distance_m ?? 0) <= 100}
          />
        </>
      )}

      {isStrengthOrNoGps && track && track.chart_points.some((p) => p.heart_rate_bpm != null && p.heart_rate_bpm > 30) && (
        <div className="card">
          <div className="card-header" style={{ marginBottom: 8 }}>
            <div>
              <h3 style={{ margin: 0 }}>Heart Rate (bpm) over Time</h3>
              <div className="muted" style={{ fontSize: 12 }}>
                Tap chart to expand, zoom X-axis, or scrub 1Hz heart rate
              </div>
            </div>
          </div>
          <FitHrTimeChart points={track.chart_points} vt1Bpm={vt1Bpm} />
        </div>
      )}

      {!isSwimming && !isCycling && !isStrengthOrNoGps && track && track.chart_points.length > 1 && (
        <>
          <div className="card">
            <div className="card-header" style={{ marginBottom: 8 }}>
              <div>
                <h3 style={{ margin: 0 }}>Heart Rate (bpm) &amp; Pace across Distance</h3>
                <div className="muted" style={{ fontSize: 12 }}>
                  Tap chart to expand, zoom X-axis, or scrub exact splits
                </div>
              </div>
            </div>
            <FitDualChart points={track.chart_points} vt1Bpm={vt1Bpm} />
          </div>
          <FitSecondaryChart points={track.chart_points} sportFamily={sportFamily} />
        </>
      )}

      {!isSwimming && !isCycling && !isStrengthOrNoGps && track && track.splits.length > 0 && (
        <div className="card">
          <h3>Per-km Splits</h3>
          <div className="table-scroll">
            <table style={{ width: "100%", borderCollapse: "collapse", fontSize: 13 }}>
              <thead>
                <tr style={{ textAlign: "left", borderBottom: "1px solid var(--border)" }}>
                  <th style={{ padding: 6 }}>Km</th>
                  <th style={{ padding: 6 }}>Pace</th>
                  <th style={{ padding: 6 }}>Avg HR</th>
                  <th style={{ padding: 6 }}>Cadence</th>
                  <th style={{ padding: 6 }}>Elev</th>
                </tr>
              </thead>
              <tbody>
                {track.splits.map((s) => (
                  <tr key={s.km_index} style={{ borderBottom: "1px solid var(--border)" }}>
                    <td style={{ padding: 6 }}>{s.km_index}</td>
                    <td style={{ padding: 6 }}>{formatPace(s.pace_sec_per_km)}</td>
                    <td style={{ padding: 6 }}>{s.avg_hr_bpm ? `${Math.round(s.avg_hr_bpm)} bpm` : "–"}</td>
                    <td style={{ padding: 6 }}>{s.avg_cadence_spm ? `${Math.round(s.avg_cadence_spm)} spm` : "–"}</td>
                    <td style={{ padding: 6 }}>+{s.elevation_gain_m.toFixed(0)} m</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </div>
      )}

      {(isCycling || isStrengthOrNoGps) && forensic && (
        <div className="card">
          <div className="card-header">
            <h3 style={{ margin: 0 }}>
              1Hz Session Telemetry ({forensic.sample_count} samples)
            </h3>
            {forensic.hr?.drift != null && (
              <span className="pill">
                HR drift {forensic.hr.drift > 0 ? "+" : ""}
                {forensic.hr.drift.toFixed(1)} bpm
              </span>
            )}
          </div>
          {forensic.hr_zones && <HrZoneBreakdownCard zones={forensic.hr_zones} />}
        </div>
      )}

      {!isSwimming && !isCycling && !isStrengthOrNoGps && forensic && (
        <div className="card">
          <div className="card-header">
            <h3 style={{ margin: 0 }}>1Hz Forensic Telemetry ({forensic.sample_count} samples)</h3>
            <span className="pill">
              Walk {Math.round(forensic.walk_seconds)}s ({forensic.walk_segments}) · Run {Math.round(forensic.run_seconds)}s ({forensic.run_segments})
            </span>
          </div>
          <div className="grid activity-stat-grid" style={{ marginBottom: 14 }}>
            <div className="card">
              <div className="muted">Pw:Hr Decoupling</div>
              <div className="metric-val">
                {forensic.pw_hr_decoupling_pct != null ? `${forensic.pw_hr_decoupling_pct.toFixed(2)}%` : "–"}
              </div>
            </div>
            <div className="card">
              <div className="muted">Pa:Hr Decoupling</div>
              <div className="metric-val">
                {forensic.pa_hr_decoupling_pct != null ? `${forensic.pa_hr_decoupling_pct.toFixed(2)}%` : "–"}
              </div>
            </div>
            <div className="card">
              <div className="muted">Left Stance &gt; 52.8%</div>
              <div
                className="metric-val"
                style={{
                  color:
                    forensic.left_stance_over_52_8_pct != null && forensic.left_stance_over_52_8_pct > 15
                      ? "var(--red)"
                      : forensic.left_stance_over_52_8_pct != null && forensic.left_stance_over_52_8_pct > 0
                      ? "var(--amber)"
                      : undefined,
                }}
              >
                {forensic.left_stance_over_52_8_pct != null ? `${forensic.left_stance_over_52_8_pct.toFixed(1)}%` : "–"}
              </div>
            </div>
            <div className="card">
              <div className="muted">Respiration (brpm)</div>
              <div className="metric-val">
                {forensic.respiration_brpm ? `${forensic.respiration_brpm.mean.toFixed(1)} (${forensic.respiration_brpm.max.toFixed(0)})` : "–"}
              </div>
            </div>
            <div className="card">
              <div className="muted">Impact Load</div>
              <div className="metric-val">
                {forensic.impact_load_total != null ? forensic.impact_load_total.toFixed(1) : "–"}
              </div>
            </div>
            <div className="card">
              <div className="muted">Zone Breaches (VT1 / VT2 / Z5)</div>
              <div
                className="metric-val"
                style={{
                  fontSize: 16,
                  color:
                    forensic.z5_breach_seconds > 0
                      ? "var(--red)"
                      : forensic.vt1_breach_seconds > 0
                      ? "var(--amber)"
                      : undefined,
                }}
              >
                {Math.round(forensic.vt1_breach_seconds)}s / {Math.round(forensic.vt2_breach_seconds)}s / {Math.round(forensic.z5_breach_seconds)}s
              </div>
            </div>
          </div>

          {forensic.directional_vectors && (
            <div style={{ marginBottom: 14, padding: 12, borderRadius: 8, border: "1px solid var(--border)", background: "var(--bg)" }}>
              <strong>
                Outbound vs Inbound Directional Split (turnaround {(forensic.directional_vectors.turnaround_distance_m / 1000).toFixed(2)} km ·{" "}
                {Math.round(forensic.directional_vectors.max_displacement_m)}m max displacement)
              </strong>
              <div style={{ display: "grid", gridTemplateColumns: "1fr 1fr", gap: 10, marginTop: 8, fontSize: 13 }}>
                <div>
                  <div className="muted">Outbound ({forensic.directional_vectors.outbound.sample_count}s)</div>
                  <div>
                    HR {forensic.directional_vectors.outbound.mean_hr?.toFixed(0) ?? "–"} bpm · Pace{" "}
                    {formatPace(forensic.directional_vectors.outbound.mean_pace_sec_per_km)} ·{" "}
                    {forensic.directional_vectors.outbound.mean_power_w?.toFixed(0) ?? "–"} W · GCT{" "}
                    {forensic.directional_vectors.outbound.mean_gct_ms?.toFixed(0) ?? "–"} ms
                  </div>
                </div>
                <div>
                  <div className="muted">Inbound ({forensic.directional_vectors.inbound.sample_count}s)</div>
                  <div>
                    HR {forensic.directional_vectors.inbound.mean_hr?.toFixed(0) ?? "–"} bpm · Pace{" "}
                    {formatPace(forensic.directional_vectors.inbound.mean_pace_sec_per_km)} ·{" "}
                    {forensic.directional_vectors.inbound.mean_power_w?.toFixed(0) ?? "–"} W · GCT{" "}
                    {forensic.directional_vectors.inbound.mean_gct_ms?.toFixed(0) ?? "–"} ms
                  </div>
                </div>
              </div>
            </div>
          )}

          {forensic.velocity_bands.length > 0 && (
            <div style={{ marginBottom: 14 }}>
              <strong>Velocity-Band Biomechanics (Active Running)</strong>
              <div className="table-scroll">
                <table style={{ width: "100%", borderCollapse: "collapse", fontSize: 12, marginTop: 6 }}>
                  <thead>
                    <tr style={{ textAlign: "left", borderBottom: "1px solid var(--border)" }}>
                      <th style={{ padding: 6 }}>Band</th>
                      <th style={{ padding: 6 }}>Sec</th>
                      <th style={{ padding: 6 }}>GCT (ms)</th>
                      <th style={{ padding: 6 }}>Cadence</th>
                      <th style={{ padding: 6 }}>Vert Osc</th>
                      <th style={{ padding: 6 }}>Vert Ratio</th>
                      <th style={{ padding: 6 }}>Stride (mm)</th>
                      <th style={{ padding: 6 }}>Power (W)</th>
                      <th style={{ padding: 6 }}>L Stance %</th>
                    </tr>
                  </thead>
                  <tbody>
                    {forensic.velocity_bands.map((vb) => (
                      <tr key={vb.band} style={{ borderBottom: "1px solid var(--border)" }}>
                        <td style={{ padding: 6 }}><strong>{vb.band}</strong></td>
                        <td style={{ padding: 6 }}>{vb.sample_count}</td>
                        <td style={{ padding: 6 }}>{vb.mean_gct_ms?.toFixed(1) ?? "–"}</td>
                        <td style={{ padding: 6 }}>{vb.mean_cadence_spm?.toFixed(0) ?? "–"}</td>
                        <td style={{ padding: 6 }}>{vb.mean_vert_osc_mm?.toFixed(1) ?? "–"}</td>
                        <td style={{ padding: 6 }}>{vb.mean_vert_ratio_pct?.toFixed(1) ?? "–"}</td>
                        <td style={{ padding: 6 }}>{vb.mean_step_length_mm?.toFixed(0) ?? "–"}</td>
                        <td style={{ padding: 6 }}>{vb.mean_power_w?.toFixed(0) ?? "–"}</td>
                        <td style={{ padding: 6 }}>{vb.mean_left_stance_balance_pct?.toFixed(1) ?? "–"}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            </div>
          )}

          {forensic.micro_events.length > 0 && (
            <div>
              <strong>Detected 1Hz Micro-Events ({forensic.micro_events.length})</strong>
              <div style={{ display: "flex", flexDirection: "column", gap: 4, marginTop: 6, fontSize: 12 }}>
                {forensic.micro_events.slice(0, 12).map((ev, i) => (
                  <div key={i} style={{ padding: "4px 8px", borderRadius: 6, background: "var(--bg)" }}>
                    <strong>[{ev.kind}]</strong> @{Math.round(ev.elapsed_s)}s: {ev.summary}
                  </div>
                ))}
              </div>
            </div>
          )}
        </div>
      )}

      {waterSport ? (
        <div className="card">
          <div className="card-header">
            <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
              <h3 style={{ margin: 0 }}>Session Feel Matrix</h3>
              {rpe != null && <span className="pill green">RPE {rpe}/10</span>}
              {sessionFeel && (
                <span className="pill">
                  {SESSION_FEEL_OPTIONS.find((o) => o.id === sessionFeel)?.label ?? sessionFeel}
                </span>
              )}
            </div>
            {contextNotice && <span className="pill">{contextNotice}</span>}
          </div>

          <div style={{ marginBottom: 12 }}>
            <div className="muted" style={{ fontSize: 12, marginBottom: 6 }}>
              Effort / RPE (1–10)
            </div>
            <div className="feel-rpe-grid">
              {[1, 2, 3, 4, 5, 6, 7, 8, 9, 10].map((val) => (
                <button
                  key={val}
                  type="button"
                  className={`feel-pill rpe ${rpe === val ? "active" : ""}`}
                  onClick={() => setRpe(rpe === val ? null : val)}
                >
                  {val}
                </button>
              ))}
            </div>
          </div>

          <div style={{ marginBottom: 12 }}>
            <div className="muted" style={{ fontSize: 12, marginBottom: 6 }}>
              Session Feel
            </div>
            <div className="feel-pills-row">
              {SESSION_FEEL_OPTIONS.map((opt) => (
                <button
                  key={opt.id}
                  type="button"
                  className={`feel-pill ${sessionFeel === opt.id ? "active" : ""}`}
                  onClick={() => setSessionFeel(sessionFeel === opt.id ? null : opt.id)}
                >
                  {opt.label}
                </button>
              ))}
            </div>
          </div>

          <label style={{ display: "block" }}>
            <div className="muted" style={{ fontSize: 12, marginBottom: 4 }}>
              Physical / Technique Check-In (optional)
            </div>
            <input
              type="text"
              value={techniqueNotes}
              onChange={(e) => setTechniqueNotes(e.target.value)}
              placeholder="e.g. Smooth catch, left shoulder tight after 1200m, clean flip turns"
            />
          </label>

          <div style={{ marginTop: 12, display: "flex", justifyContent: "flex-end" }}>
            <button className="primary" disabled={savingContext} onClick={() => void handleSaveFeelMatrix()}>
              {savingContext ? "Saving…" : "Save Session Feel"}
            </button>
          </div>
        </div>
      ) : (
        <div className="card">
          <div className="card-header">
            <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
              <h3 style={{ margin: 0 }}>Post-Run Context &amp; Sweat Matrix</h3>
              {a.post_run_context?.weight_source && (
                <span className="pill">weight: {a.post_run_context.weight_source}</span>
              )}
              {pairingOffsetLabel && (
                <span className="pill">{pairingOffsetLabel}</span>
              )}
              <span className={`pill ${effectiveTempSource === "watch_internal" ? "amber" : "green"}`}>
                temp: {effectiveTempSource}
              </span>
            </div>
            {contextNotice && <span className="pill">{contextNotice}</span>}
          </div>
          <div style={{ display: "grid", gridTemplateColumns: "1fr 1fr", gap: 12 }}>
            <label>
              <div className="muted" style={{ fontSize: 12 }}>Shoe Model</div>
              <input
                type="text"
                value={shoeModel}
                onChange={(e) => setShoeModel(e.target.value)}
                placeholder="e.g. Superblast 2"
              />
            </label>
            <label>
              <div className="muted" style={{ fontSize: 12 }}>Shoe Size</div>
              <input
                type="text"
                value={shoeSize}
                onChange={(e) => setShoeSize(e.target.value)}
                placeholder="e.g. EU 43"
              />
            </label>
            <label>
              <div className="muted" style={{ fontSize: 12 }}>Fluid Consumed (ml)</div>
              <input
                type="number"
                value={fluidMl}
                onChange={(e) => {
                  const v = e.target.value;
                  setFluidMl(v);
                  if (v.trim() !== "") setFluidIntakeConfirmed(true);
                }}
                placeholder="e.g. 500"
              />
            </label>
            <label>
              <div className="muted" style={{ fontSize: 12 }}>Garmin Tempe Sensor Used</div>
              <select
                value={tempeChoice}
                onChange={(e) => setTempeChoice(e.target.value as "unconfirmed" | "yes" | "no")}
              >
                <option value="unconfirmed">Unconfirmed</option>
                <option value="yes">Yes (Garmin Tempe)</option>
                <option value="no">No (Watch Internal)</option>
              </select>
            </label>
            <label>
              <div className="muted" style={{ fontSize: 12 }}>Pre-Run Weight (kg)</div>
              <input
                type="number"
                step="0.05"
                value={preWeight}
                onChange={(e) => setPreWeight(e.target.value)}
                placeholder="e.g. 74.2"
              />
            </label>
            <label>
              <div className="muted" style={{ fontSize: 12 }}>Post-Run Weight (kg)</div>
              <input
                type="number"
                step="0.05"
                value={postWeight}
                onChange={(e) => setPostWeight(e.target.value)}
                placeholder="e.g. 73.1"
              />
            </label>
          </div>

          <label style={{ display: "flex", alignItems: "center", gap: 8, marginTop: 10 }}>
            <input
              type="checkbox"
              checked={fluidIntakeConfirmed}
              onChange={(e) => setFluidIntakeConfirmed(e.target.checked)}
            />
            <span style={{ fontSize: 13 }}>Confirm Intra-Run Fluid Intake (upgrades Sweat Matrix to Final Verified)</span>
          </label>

          <div className="muted" style={{ fontSize: 13, marginTop: 10, marginBottom: 10 }}>
            {liveProvisionalSweatRateLHr == null && liveFinalSweatRateLHr == null ? (
              <span>No pre/post weigh-in within activity window</span>
            ) : (
              <>
                Provisional Rate (pre - post):{" "}
                <strong>{liveProvisionalSweatRateLHr != null ? `${liveProvisionalSweatRateLHr.toFixed(2)} L/hr` : "–"}</strong>
                {" · "}Final Verified:{" "}
                <strong>{liveFinalSweatRateLHr != null ? `${liveFinalSweatRateLHr.toFixed(2)} L/hr` : "Pending Intake Confirmation"}</strong>
              </>
            )}
          </div>

          <div style={{ display: "grid", gridTemplateColumns: "1fr 1fr 1fr 1fr", gap: 10 }}>
            <label>
              <div className="muted" style={{ fontSize: 12 }}>Left Achilles (0–10)</div>
              <input type="number" min={0} max={10} value={leftAchilles} onChange={(e) => setLeftAchilles(e.target.value)} />
            </label>
            <label>
              <div className="muted" style={{ fontSize: 12 }}>Lumbar / Sciatica (0–10)</div>
              <input type="number" min={0} max={10} value={lumbarSciatica} onChange={(e) => setLumbarSciatica(e.target.value)} />
            </label>
            <label>
              <div className="muted" style={{ fontSize: 12 }}>Right Ankle (0–10)</div>
              <input type="number" min={0} max={10} value={rightAnkle} onChange={(e) => setRightAnkle(e.target.value)} />
            </label>
            <label>
              <div className="muted" style={{ fontSize: 12 }}>Calves / Soleus (0–10)</div>
              <input type="number" min={0} max={10} value={calvesSoleus} onChange={(e) => setCalvesSoleus(e.target.value)} />
            </label>
          </div>

          <div style={{ marginTop: 12, display: "flex", justifyContent: "flex-end" }}>
            <button className="primary" disabled={savingContext} onClick={() => void handleSavePostRunContext()}>
              {savingContext ? "Saving…" : "Save Post-Run Context"}
            </button>
          </div>
        </div>
      )}
    </>
  );
}

function computeNiceKmStep(maxKm: number, zoom = 1): number {
  const targetLabels = Math.min(20, Math.max(4, Math.round(5 * zoom)));
  const raw = Math.max(0.1, maxKm / targetLabels);
  const candidates = [0.2, 0.5, 1, 2, 3, 5, 10, 15, 20, 25];
  return candidates.find((c) => c >= raw) ?? Math.ceil(raw);
}

function findNearestTrackPoint(points: FitTrackPoint[], targetDistM: number): FitTrackPoint | null {
  if (points.length === 0) return null;
  let lo = 0;
  let hi = points.length - 1;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (points[mid].distance_m < targetDistM) {
      lo = mid + 1;
    } else {
      hi = mid;
    }
  }
  if (lo > 0) {
    const prev = points[lo - 1];
    const curr = points[lo];
    if (Math.abs(prev.distance_m - targetDistM) <= Math.abs(curr.distance_m - targetDistM)) {
      return prev;
    }
  }
  return points[lo];
}

function findNearestTrackPointByTime(points: FitTrackPoint[], targetTimeSec: number): FitTrackPoint | null {
  if (points.length === 0) return null;
  let lo = 0;
  let hi = points.length - 1;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    const t = points[mid].time_sec ?? points[mid].timestamp_sec;
    if (t < targetTimeSec) {
      lo = mid + 1;
    } else {
      hi = mid;
    }
  }
  if (lo > 0) {
    const prev = points[lo - 1];
    const curr = points[lo];
    const prevT = prev.time_sec ?? prev.timestamp_sec;
    const currT = curr.time_sec ?? curr.timestamp_sec;
    if (Math.abs(prevT - targetTimeSec) <= Math.abs(currT - targetTimeSec)) {
      return prev;
    }
  }
  return points[lo];
}

function computeNiceTimeStepSec(maxTimeSec: number, zoom = 1): number {
  const targetLabels = Math.min(18, Math.max(4, Math.round(5 * zoom)));
  const raw = Math.max(15, maxTimeSec / targetLabels);
  const candidates = [15, 30, 60, 120, 300, 600, 900, 1200, 1800, 3600];
  return candidates.find((c) => c >= raw) ?? Math.ceil(raw / 600) * 600;
}

function HrZoneBreakdownCard({ zones }: { zones: HrZoneSeconds }) {
  const total = Math.max(
    1,
    zones.z1_sec + zones.z2_sec + zones.z3_sec + zones.z4_sec + zones.z5_sec
  );
  const hasBounds =
    zones.z1_max != null &&
    zones.z2_max != null &&
    zones.z3_max != null &&
    zones.z4_max != null;
  const rows = [
    {
      label: "Z1 Easy",
      range: hasBounds ? `≤${zones.z1_max} bpm` : null,
      sec: zones.z1_sec,
      color: "var(--muted)",
    },
    {
      label: "Z2 Aero",
      range: hasBounds ? `${zones.z1_max! + 1}–${zones.z2_max} bpm` : null,
      sec: zones.z2_sec,
      color: "var(--accent-primary)",
    },
    {
      label: "Z3 Tempo",
      range: hasBounds ? `${zones.z2_max! + 1}–${zones.z3_max} bpm` : null,
      sec: zones.z3_sec,
      color: "var(--chart-teal)",
    },
    {
      label: "Z4 Thr",
      range: hasBounds ? `${zones.z3_max! + 1}–${zones.z4_max} bpm` : null,
      sec: zones.z4_sec,
      color: "var(--amber)",
    },
    {
      label: "Z5 Max",
      range: hasBounds ? `>${zones.z4_max} bpm` : null,
      sec: zones.z5_sec,
      color: "var(--red)",
    },
  ];
  return (
    <div className="hr-zone-bars">
      {rows.map((r) => {
        const pct = Math.round((r.sec / total) * 100);
        return (
          <div key={r.label} className="hr-zone-row">
            <div className="hr-zone-label">
              <strong>{r.label}</strong>
              {r.range && <span className="muted hr-zone-range">{r.range}</span>}
            </div>
            <div className="hr-zone-track">
              <div
                className="hr-zone-fill"
                style={{ width: `${Math.min(100, pct)}%`, background: r.color }}
              />
            </div>
            <span className="muted" style={{ textAlign: "right", fontVariantNumeric: "tabular-nums" }}>
              {formatDuration(r.sec)} ({pct}%)
            </span>
          </div>
        );
      })}
    </div>
  );
}

function FitHrTimeChart({
  points,
  vt1Bpm,
  vt1Label,
}: {
  points: FitTrackPoint[];
  vt1Bpm?: number | null;
  vt1Label?: string;
}) {
  const getT = (p: FitTrackPoint) => p.time_sec ?? p.timestamp_sec;
  const maxTime = Math.max(1, getT(points[points.length - 1]));
  const hrs = points.map((p) => p.heart_rate_bpm).filter((v): v is number => v != null && v > 30);
  const minHrRaw = hrs.length ? Math.min(...hrs) - 5 : 85;
  const maxHrRaw = hrs.length ? Math.max(...hrs, vt1Bpm ?? 0) + 5 : 185;
  const minHr = Math.max(40, Math.floor(minHrRaw / 5) * 5);
  const maxHr = Math.max(minHr + 20, Math.ceil(maxHrRaw / 5) * 5);

  const W = 640;
  const H = 215;
  const left = 46;
  const right = 616;
  const top = 22;
  const bottom = 183;
  const plotW = right - left;
  const plotH = bottom - top;

  const toX = (tSec: number) => left + (tSec / maxTime) * plotW;
  const toHrY = (hr: number) => bottom - ((hr - minHr) / Math.max(1, maxHr - minHr)) * plotH;

  const fractions = [0, 0.25, 0.5, 0.75, 1];
  const leftTicks = fractions.map((f) => {
    const val = Math.round(minHr + f * (maxHr - minHr));
    const y = toHrY(val);
    return { val, y, label: `${val}`, yFrac: y / H, color: "var(--red)" };
  });

  const vt1Y = vt1Bpm != null && vt1Bpm >= minHr && vt1Bpm <= maxHr ? toHrY(vt1Bpm) : null;

  return (
    <ExpandableChart
      title="Heart Rate (bpm) over Time"
      subtitle={`${formatElapsedAxis(maxTime)} · Left axis HR (bpm)`}
      plotLeftFrac={left / W}
      plotRightFrac={right / W}
      leftAxis={leftTicks.map((t) => ({ label: t.label, yFrac: t.yFrac, color: t.color }))}
      resolveScrub={(xNorm) => {
        const pt = findNearestTrackPointByTime(points, xNorm * maxTime);
        if (!pt) return null;
        const tVal = getT(pt);
        const hrText = pt.heart_rate_bpm != null ? `${Math.round(pt.heart_rate_bpm)} bpm` : "HR –";
        const extras: string[] = [];
        if (pt.power_w != null) extras.push(`${Math.round(pt.power_w)} W`);
        if (pt.cadence_spm != null) extras.push(`${Math.round(pt.cadence_spm)} rpm`);
        return {
          xFrac: toX(tVal) / W,
          primary: `${formatElapsedAxis(tVal)} · ${hrText}`,
          secondary: extras.length > 0 ? extras.join(" · ") : undefined,
        };
      }}
      legend={
        <div className="chart-legend" style={{ marginTop: 0 }}>
          <span className="legend-item">
            <span className="legend-line" style={{ background: "var(--red)" }} /> Heart Rate (bpm)
          </span>
          {vt1Bpm != null && (
            <span className="legend-item">
              <span className="legend-line" style={{ background: "var(--amber)" }} />{" "}
              {vt1Label ?? `VT1 (${vt1Bpm} bpm)`}
            </span>
          )}
        </div>
      }
    >
      {({ expanded, zoom, compact }) => {
        const useCompactBox = compact && !expanded;
        const svgW = useCompactBox ? 420 : W;
        const svgL = useCompactBox ? 42 : left;
        const svgR = useCompactBox ? 404 : right;
        const svgPlotW = svgR - svgL;
        const xFor = (tSec: number) => svgL + (tSec / maxTime) * svgPlotW;
        const axisFont = useCompactBox ? 13 : expanded && compact ? 12.5 : 10;

        const hrPts = points.filter((p) => p.heart_rate_bpm != null && p.heart_rate_bpm > 30);
        const hrDrawPath = hrPts
          .map((p, i) => `${i === 0 ? "M" : "L"}${xFor(getT(p)).toFixed(1)},${toHrY(p.heart_rate_bpm!).toFixed(1)}`)
          .join(" ");
        const hrAreaPath =
          hrPts.length >= 2
            ? `${hrDrawPath} L${xFor(getT(hrPts[hrPts.length - 1])).toFixed(1)},${bottom} L${xFor(getT(hrPts[0])).toFixed(1)},${bottom} Z`
            : "";

        const stepSec = computeNiceTimeStepSec(maxTime, expanded ? zoom : useCompactBox ? 0.7 : 1);
        const tTicks: number[] = [0];
        for (let t = stepSec; t < maxTime - stepSec * 0.3; t += stepSec) {
          tTicks.push(t);
        }
        if (maxTime > 30) tTicks.push(maxTime);

        return (
          <svg
            viewBox={`0 0 ${svgW} ${H}`}
            style={{ width: "100%", height: "auto", minHeight: expanded ? 220 : undefined, display: "block" }}
          >
            <text x={svgL - 6} y={14} textAnchor="end" fontSize={axisFont} fontWeight={600} fill="var(--red)">
              bpm
            </text>
            {leftTicks.map((t, idx) => (
              <g key={idx}>
                <line x1={svgL} y1={t.y} x2={svgR} y2={t.y} stroke="var(--border)" strokeDasharray="3 3" />
                <text x={svgL - 6} y={t.y + 4} textAnchor="end" fontSize={axisFont} fill="var(--red)" opacity={0.9}>
                  {t.label}
                </text>
              </g>
            ))}
            {vt1Y != null && (
              <>
                <line x1={svgL} y1={vt1Y} x2={svgR} y2={vt1Y} stroke="var(--amber)" strokeDasharray="5 4" opacity={0.85} />
                <text x={svgL + 4} y={Math.max(top + 11, vt1Y - 4)} fontSize={Math.max(9.5, axisFont - 1)} fontWeight={600} fill="var(--amber)">
                  {vt1Label ?? `VT1 ${vt1Bpm}`}
                </text>
              </>
            )}
            {tTicks.map((tVal, idx) => {
              const x = xFor(Math.min(maxTime, tVal));
              const anchor = idx === 0 ? "start" : idx === tTicks.length - 1 ? "end" : "middle";
              return (
                <g key={`${tVal}-${idx}`}>
                  <line x1={x} y1={top} x2={x} y2={bottom} stroke="var(--border)" strokeOpacity={0.45} />
                  <text x={x} y={204} textAnchor={anchor} fontSize={axisFont} fill="var(--muted)">
                    {formatElapsedAxis(tVal)}
                  </text>
                </g>
              );
            })}
            {hrAreaPath && <path d={hrAreaPath} fill="var(--red)" opacity={0.12} />}
            {hrDrawPath && <path d={hrDrawPath} fill="none" stroke="var(--red)" strokeWidth={useCompactBox ? 2.2 : 2} />}
          </svg>
        );
      }}
    </ExpandableChart>
  );
}

function SwimLengthsChart({
  lengths,
  laps,
}: {
  lengths: SwimLength[];
  laps: FitLap[];
}) {
  const items =
    lengths.length > 0
      ? lengths.map((l) => ({
          index: l.length_index,
          isActive: l.is_active,
          isOutlier: Boolean(l.is_outlier),
          pace100: l.pace_sec_per_100m ?? null,
          swolf: l.swolf ?? null,
          strokes: l.strokes ?? null,
          strokeType: l.stroke_type ?? null,
          hr: l.avg_hr_bpm ?? null,
          durSec: l.is_active ? l.timer_sec : l.elapsed_sec,
          unitLabel: "Len",
        }))
      : laps.map((lap, idx) => ({
          index: idx + 1,
          isActive: lap.distance_m > 0,
          isOutlier: false,
          pace100:
            lap.pace_sec_per_100m ??
            (lap.distance_m > 0 && lap.moving_sec > 0 ? lap.moving_sec / (lap.distance_m / 100) : null),
          swolf: lap.swolf ?? null,
          strokes: lap.total_strokes ?? null,
          strokeType: lap.swim_stroke ?? null,
          hr: lap.avg_hr_bpm ?? null,
          durSec: lap.moving_sec || lap.elapsed_sec,
          unitLabel: "Lap",
        }));

  if (items.length === 0) return null;

  const validPaces = items
    .map((i) => i.pace100)
    .filter((v): v is number => v != null && v > 15 && v < 600);
  const nonOutlierPaces = items
    .filter((i) => !i.isOutlier)
    .map((i) => i.pace100)
    .filter((v): v is number => v != null && v > 15 && v < 600);
  const paces = nonOutlierPaces.length >= 3 ? nonOutlierPaces : validPaces;

  const validSwolfs = items
    .map((i) => i.swolf)
    .filter((v): v is number => v != null && v > 10 && v < 200);
  const nonOutlierSwolfs = items
    .filter((i) => !i.isOutlier)
    .map((i) => i.swolf)
    .filter((v): v is number => v != null && v > 10 && v < 200);
  const swolfs = nonOutlierSwolfs.length >= 3 ? nonOutlierSwolfs : validSwolfs;

  const minPace = paces.length ? Math.max(20, Math.floor((Math.min(...paces) - 5) / 5) * 5) : 60;
  const maxPace = paces.length ? Math.max(minPace + 20, Math.ceil((Math.max(...paces) + 5) / 5) * 5) : 160;
  const hasSwolf = swolfs.length >= 2;
  const minSwolf = hasSwolf ? Math.max(10, Math.floor((Math.min(...swolfs) - 3) / 2) * 2) : 20;
  const maxSwolf = hasSwolf ? Math.max(minSwolf + 10, Math.ceil((Math.max(...swolfs) + 3) / 2) * 2) : 60;

  const W = 640;
  const H = 220;
  const left = 48;
  const right = 586;
  const top = 22;
  const bottom = 186;
  const plotW = right - left;
  const plotH = bottom - top;

  const toPaceHeightY = (p: number) => bottom - ((maxPace - p) / Math.max(1, maxPace - minPace)) * plotH;
  const toSwolfY = (s: number) => bottom - ((s - minSwolf) / Math.max(1, maxSwolf - minSwolf)) * plotH;

  const fractions = [0, 0.25, 0.5, 0.75, 1];
  const leftTicks = fractions.map((f) => {
    const val = maxPace - f * (maxPace - minPace);
    const y = toPaceHeightY(val);
    return {
      label: formatSwimPace(val).replace("/100m", ""),
      y,
      yFrac: y / H,
      color: "var(--accent-primary)",
    };
  });
  const rightTicks = hasSwolf
    ? fractions.map((f) => {
        const val = Math.round(minSwolf + f * (maxSwolf - minSwolf));
        const y = toSwolfY(val);
        return { label: `${val}`, y, yFrac: y / H, color: "var(--amber)" };
      })
    : undefined;

  return (
    <ExpandableChart
      title={lengths.length > 0 ? "Swim Length Pace (/100m) & SWOLF" : "Swim Lap Pace (/100m) & SWOLF"}
      subtitle={`${items.filter((i) => i.isActive).length} active · ${items.filter((i) => !i.isActive).length} rest`}
      plotLeftFrac={left / W}
      plotRightFrac={right / W}
      leftAxis={leftTicks.map((t) => ({ label: t.label, yFrac: t.yFrac, color: t.color }))}
      rightAxis={rightTicks?.map((t) => ({ label: t.label, yFrac: t.yFrac, color: t.color }))}
      resolveScrub={(xNorm) => {
        const idx = Math.min(items.length - 1, Math.max(0, Math.round(xNorm * (items.length - 1))));
        const item = items[idx];
        const xCenter = left + ((idx + 0.5) / items.length) * plotW;
        const primary = item.isActive
          ? `${item.unitLabel} #${item.index} (${item.strokeType ?? "active"}${item.isOutlier ? ", outlier" : ""}) · ${formatSwimPace(item.pace100)}`
          : `${item.unitLabel} #${item.index} (Rest ${formatDuration(item.durSec)})`;
        const extras: string[] = [];
        if (item.isActive && item.swolf != null) extras.push(`SWOLF ${item.swolf.toFixed(0)}`);
        if (item.isActive && item.strokes != null) extras.push(`${item.strokes} strokes`);
        if (item.hr != null) extras.push(`${Math.round(item.hr)} bpm`);
        return {
          xFrac: xCenter / W,
          primary,
          secondary: extras.length > 0 ? extras.join(" · ") : undefined,
        };
      }}
      legend={
        <div className="chart-legend" style={{ marginTop: 0 }}>
          <span className="legend-item">
            <span className="legend-swatch" style={{ background: "var(--accent-primary)" }} /> Active Pace (/100m, taller = faster)
          </span>
          <span className="legend-item">
            <span className="legend-swatch" style={{ background: "var(--muted)", opacity: 0.4 }} /> Rest Interval
          </span>
          {hasSwolf && (
            <span className="legend-item">
              <span className="legend-line" style={{ background: "var(--amber)" }} /> SWOLF
            </span>
          )}
        </div>
      }
    >
      {({ expanded, compact }) => {
        const useCompactBox = compact && !expanded;
        const svgW = useCompactBox ? 420 : W;
        const svgL = useCompactBox ? 46 : left;
        const svgR = useCompactBox ? 370 : right;
        const svgPlotW = svgR - svgL;
        const axisFont = useCompactBox ? 13 : expanded && compact ? 12.5 : 10;
        const barSlot = svgPlotW / items.length;
        const barW = Math.max(3, barSlot * 0.72);
        const labelEvery = Math.max(1, Math.ceil(items.length / (useCompactBox ? 6 : 12)));

        const swolfLine = hasSwolf
          ? items
              .map((item, idx) => ({ item, idx }))
              .filter(({ item }) => item.isActive && item.swolf != null)
              .map(({ item, idx }, i) => {
                const clampedY = Math.min(bottom, Math.max(top, toSwolfY(item.swolf!)));
                return `${i === 0 ? "M" : "L"}${(svgL + (idx + 0.5) * barSlot).toFixed(1)},${clampedY.toFixed(1)}`;
              })
              .join(" ")
          : "";

        return (
          <svg
            viewBox={`0 0 ${svgW} ${H}`}
            style={{ width: "100%", height: "auto", minHeight: expanded ? 230 : undefined, display: "block" }}
          >
            <text x={svgL - 6} y={14} textAnchor="end" fontSize={axisFont} fontWeight={600} fill="var(--accent-primary)">
              /100m
            </text>
            {rightTicks && (
              <text
                x={expanded ? svgR + 6 : svgR - 6}
                y={14}
                textAnchor={expanded ? "start" : "end"}
                fontSize={axisFont}
                fontWeight={600}
                fill="var(--amber)"
              >
                SWOLF
              </text>
            )}
            {leftTicks.map((t, idx) => (
              <g key={idx}>
                <line x1={svgL} y1={t.y} x2={svgR} y2={t.y} stroke="var(--border)" strokeDasharray="3 3" />
                <text x={svgL - 6} y={t.y + 4} textAnchor="end" fontSize={axisFont} fill="var(--accent-primary)" opacity={0.9}>
                  {t.label}
                </text>
                {rightTicks && (
                  <text x={svgR + 6} y={rightTicks[idx].y + 4} textAnchor="start" fontSize={axisFont} fill="var(--amber)" opacity={0.9}>
                    {rightTicks[idx].label}
                  </text>
                )}
              </g>
            ))}
            {items.map((item, idx) => {
              const x = svgL + idx * barSlot + (barSlot - barW) / 2;
              const y =
                item.isActive && item.pace100 != null
                  ? Math.min(bottom - 4, Math.max(top, toPaceHeightY(item.pace100)))
                  : bottom - 12;
              const h = Math.max(3, bottom - y);
              return (
                <g key={item.index}>
                  <rect
                    x={x}
                    y={y}
                    width={barW}
                    height={h}
                    rx={2}
                    fill={
                      !item.isActive
                        ? "var(--muted)"
                        : item.isOutlier
                          ? "var(--amber)"
                          : "var(--accent-primary)"
                    }
                    opacity={item.isActive ? (item.isOutlier ? 0.45 : 0.8) : 0.35}
                  />
                  {(idx % labelEvery === 0 || idx === items.length - 1) && (
                    <text
                      x={x + barW / 2}
                      y={205}
                      textAnchor="middle"
                      fontSize={axisFont}
                      fill="var(--muted)"
                    >
                      #{item.index}
                    </text>
                  )}
                </g>
              );
            })}
            {swolfLine && (
              <path d={swolfLine} fill="none" stroke="var(--amber)" strokeWidth={2} />
            )}
          </svg>
        );
      }}
    </ExpandableChart>
  );
}

function CyclingHrSpeedChart({
  points,
  vt1Bpm,
}: {
  points: FitTrackPoint[];
  vt1Bpm?: number | null;
}) {
  const maxDist = points[points.length - 1]?.distance_m ?? 0;
  const useTimeAxis = maxDist <= 100;
  const getT = (p: FitTrackPoint) => p.time_sec ?? p.timestamp_sec;
  const maxX = Math.max(1, useTimeAxis ? getT(points[points.length - 1]) : maxDist);
  const maxKm = maxDist / 1000;

  const hrs = points.map((p) => p.heart_rate_bpm).filter((v): v is number => v != null && v > 30);
  const minHr = Math.max(40, Math.floor((hrs.length ? Math.min(...hrs) - 5 : 85) / 5) * 5);
  const maxHr = Math.max(minHr + 20, Math.ceil((hrs.length ? Math.max(...hrs, vt1Bpm ?? 0) + 5 : 185) / 5) * 5);

  const speeds = points.map((p) => p.speed_mps * 3.6).filter((s) => s > 0.5 && s < 100);
  const minSpd = speeds.length ? Math.max(0, Math.floor((Math.min(...speeds) - 3) / 5) * 5) : 0;
  const maxSpd = speeds.length ? Math.max(minSpd + 15, Math.ceil((Math.max(...speeds) + 3) / 5) * 5) : 45;

  const W = 640;
  const H = 220;
  const left = 46;
  const right = 592;
  const top = 22;
  const bottom = 188;
  const plotW = right - left;
  const plotH = bottom - top;

  const xValOf = (p: FitTrackPoint) => (useTimeAxis ? getT(p) : p.distance_m);
  const toX = (v: number) => left + (v / maxX) * plotW;
  const toHrY = (hr: number) => bottom - ((hr - minHr) / Math.max(1, maxHr - minHr)) * plotH;
  const toSpdY = (spd: number) => bottom - ((spd - minSpd) / Math.max(1, maxSpd - minSpd)) * plotH;

  const fractions = [0, 0.25, 0.5, 0.75, 1];
  const leftTicks = fractions.map((f) => {
    const val = Math.round(minHr + f * (maxHr - minHr));
    const y = toHrY(val);
    return { label: `${val}`, y, yFrac: y / H, color: "var(--red)" };
  });
  const rightTicks = fractions.map((f) => {
    const val = Math.round(minSpd + f * (maxSpd - minSpd));
    const y = toSpdY(val);
    return { label: `${val}`, y, yFrac: y / H, color: "var(--accent-primary)" };
  });

  const vt1Y = vt1Bpm != null && vt1Bpm >= minHr && vt1Bpm <= maxHr ? toHrY(vt1Bpm) : null;

  return (
    <ExpandableChart
      title="Heart Rate & Speed"
      subtitle={`${useTimeAxis ? formatElapsedAxis(maxX) : `${maxKm.toFixed(2)} km`} · Left HR (bpm) · Right Speed (km/h)`}
      plotLeftFrac={left / W}
      plotRightFrac={right / W}
      leftAxis={leftTicks.map((t) => ({ label: t.label, yFrac: t.yFrac, color: t.color }))}
      rightAxis={rightTicks.map((t) => ({ label: t.label, yFrac: t.yFrac, color: t.color }))}
      resolveScrub={(xNorm) => {
        const pt = useTimeAxis
          ? findNearestTrackPointByTime(points, xNorm * maxX)
          : findNearestTrackPoint(points, xNorm * maxX);
        if (!pt) return null;
        const posLabel = useTimeAxis
          ? formatElapsedAxis(getT(pt))
          : `${(pt.distance_m / 1000).toFixed(2)} km`;
        const hrText = pt.heart_rate_bpm != null ? `${Math.round(pt.heart_rate_bpm)} bpm` : "HR –";
        const spdText = `${(pt.speed_mps * 3.6).toFixed(1)} km/h`;
        const extras: string[] = [];
        if (pt.power_w != null) extras.push(`${Math.round(pt.power_w)} W`);
        if (pt.cadence_spm != null) extras.push(`${Math.round(pt.cadence_spm)} rpm`);
        if (pt.altitude_m != null) extras.push(`Elev ${Math.round(pt.altitude_m)}m`);
        return {
          xFrac: toX(xValOf(pt)) / W,
          primary: `${posLabel} · ${hrText} · ${spdText}`,
          secondary: extras.length > 0 ? extras.join(" · ") : undefined,
        };
      }}
      legend={
        <div className="chart-legend" style={{ marginTop: 0 }}>
          <span className="legend-item">
            <span className="legend-line" style={{ background: "var(--red)" }} /> Heart Rate (bpm)
          </span>
          <span className="legend-item">
            <span className="legend-line" style={{ background: "var(--accent-primary)" }} /> Speed (km/h)
          </span>
        </div>
      }
    >
      {({ expanded, zoom, compact }) => {
        const useCompactBox = compact && !expanded;
        const svgW = useCompactBox ? 420 : W;
        const svgL = useCompactBox ? 44 : left;
        const svgR = useCompactBox ? 374 : right;
        const svgPlotW = svgR - svgL;
        const xFor = (v: number) => svgL + (v / maxX) * svgPlotW;
        const axisFont = useCompactBox ? 13 : expanded && compact ? 12.5 : 10;

        const hrPath = points
          .filter((p) => p.heart_rate_bpm != null && p.heart_rate_bpm > 30)
          .map((p, i) => `${i === 0 ? "M" : "L"}${xFor(xValOf(p)).toFixed(1)},${toHrY(p.heart_rate_bpm!).toFixed(1)}`)
          .join(" ");
        const spdPath = points
          .filter((p) => p.speed_mps > 0.2)
          .map((p, i) => `${i === 0 ? "M" : "L"}${xFor(xValOf(p)).toFixed(1)},${toSpdY(p.speed_mps * 3.6).toFixed(1)}`)
          .join(" ");

        const xTicks = useTimeAxis
          ? (() => {
              const step = computeNiceTimeStepSec(maxX, expanded ? zoom : useCompactBox ? 0.7 : 1);
              const out = [0];
              for (let t = step; t < maxX - step * 0.3; t += step) out.push(t);
              if (maxX > 30) out.push(maxX);
              return out.map((t) => ({ val: t, label: t === 0 ? "0:00" : formatElapsedAxis(t) }));
            })()
          : (() => {
              const stepKm = computeNiceKmStep(maxKm, expanded ? zoom : useCompactBox ? 0.7 : 1);
              const out = [0];
              for (let k = stepKm; k < maxKm - stepKm * 0.3; k += stepKm) out.push(Number(k.toFixed(1)));
              if (maxKm > 0.2) out.push(Number(maxKm.toFixed(1)));
              return out.map((k) => ({ val: Math.min(maxX, k * 1000), label: k === 0 ? "0" : `${k} km` }));
            })();

        return (
          <svg
            viewBox={`0 0 ${svgW} ${H}`}
            style={{ width: "100%", height: "auto", minHeight: expanded ? 240 : undefined, display: "block" }}
          >
            <text x={svgL - 6} y={14} textAnchor="end" fontSize={axisFont} fontWeight={600} fill="var(--red)">
              bpm
            </text>
            <text x={svgR + 6} y={14} textAnchor="start" fontSize={axisFont} fontWeight={600} fill="var(--accent-primary)">
              km/h
            </text>
            {leftTicks.map((t, idx) => (
              <g key={idx}>
                <line x1={svgL} y1={t.y} x2={svgR} y2={t.y} stroke="var(--border)" strokeDasharray="3 3" />
                <text x={svgL - 6} y={t.y + 4} textAnchor="end" fontSize={axisFont} fill="var(--red)" opacity={0.9}>
                  {t.label}
                </text>
                <text x={svgR + 6} y={rightTicks[idx].y + 4} textAnchor="start" fontSize={axisFont} fill="var(--accent-primary)" opacity={0.9}>
                  {rightTicks[idx].label}
                </text>
              </g>
            ))}
            {vt1Y != null && (
              <line x1={svgL} y1={vt1Y} x2={svgR} y2={vt1Y} stroke="var(--amber)" strokeDasharray="5 4" opacity={0.85} />
            )}
            {xTicks.map((tick, idx) => {
              const x = xFor(tick.val);
              const anchor = idx === 0 ? "start" : idx === xTicks.length - 1 ? "end" : "middle";
              return (
                <g key={`${tick.val}-${idx}`}>
                  <line x1={x} y1={top} x2={x} y2={bottom} stroke="var(--border)" strokeOpacity={0.45} />
                  <text x={x} y={209} textAnchor={anchor} fontSize={axisFont} fill="var(--muted)">
                    {tick.label}
                  </text>
                </g>
              );
            })}
            {spdPath && <path d={spdPath} fill="none" stroke="var(--accent-primary)" strokeWidth={useCompactBox ? 2.2 : 2} opacity={0.84} />}
            {hrPath && <path d={hrPath} fill="none" stroke="var(--red)" strokeWidth={useCompactBox ? 2.2 : 2} />}
          </svg>
        );
      }}
    </ExpandableChart>
  );
}

function FitDualChart({
  points,
  vt1Bpm,
}: {
  points: FitTrackPoint[];
  vt1Bpm?: number | null;
}) {
  const maxDist = Math.max(1, points[points.length - 1]?.distance_m ?? 1);
  const maxKm = maxDist / 1000;
  const hrs = points.map((p) => p.heart_rate_bpm).filter((v): v is number => v != null && v > 30);
  const minHrRaw = hrs.length ? Math.min(...hrs) - 5 : 90;
  const maxHrRaw = hrs.length ? Math.max(...hrs, vt1Bpm ?? 0) + 5 : 190;
  const minHr = Math.max(40, Math.floor(minHrRaw / 5) * 5);
  const maxHr = Math.max(minHr + 20, Math.ceil(maxHrRaw / 5) * 5);

  const paces = points.map((p) => p.pace_sec_per_km).filter((v): v is number => v != null && v > 90 && v < 900);
  const minPaceRaw = paces.length ? Math.min(...paces) - 10 : 240;
  const maxPaceRaw = paces.length ? Math.max(...paces) + 10 : 480;
  const minPace = Math.max(90, Math.floor(minPaceRaw / 15) * 15);
  const maxPace = Math.max(minPace + 60, Math.ceil(maxPaceRaw / 15) * 15);

  const W = 640;
  const H = 220;
  const left = 46;
  const right = 592;
  const top = 22;
  const bottom = 188;
  const plotW = right - left;
  const plotH = bottom - top;

  const toX = (distM: number) => left + (distM / maxDist) * plotW;
  const toHrY = (hr: number) => bottom - ((hr - minHr) / Math.max(1, maxHr - minHr)) * plotH;
  const toPaceY = (pace: number) => bottom - ((maxPace - pace) / Math.max(1, maxPace - minPace)) * plotH;

  const fractions = [0, 0.25, 0.5, 0.75, 1];
  const leftTicks = fractions.map((f) => {
    const val = Math.round(minHr + f * (maxHr - minHr));
    const y = toHrY(val);
    return { val, y, label: `${val}`, yFrac: y / H, color: "var(--red)" };
  });
  const rightTicks = fractions.map((f) => {
    const paceVal = maxPace - f * (maxPace - minPace);
    const y = toPaceY(paceVal);
    return {
      val: paceVal,
      y,
      label: formatPace(paceVal).replace("/km", ""),
      yFrac: y / H,
      color: "var(--accent-primary)",
    };
  });

  const vt1Y =
    vt1Bpm != null && vt1Bpm >= minHr && vt1Bpm <= maxHr ? toHrY(vt1Bpm) : null;

  return (
    <ExpandableChart
      title="Heart Rate & Pace across Distance"
      subtitle={`${maxKm.toFixed(2)} km · Left axis HR (bpm) · Right axis Pace (/km)`}
      plotLeftFrac={left / W}
      plotRightFrac={right / W}
      leftAxis={leftTicks.map((t) => ({ label: t.label, yFrac: t.yFrac, color: t.color }))}
      rightAxis={rightTicks.map((t) => ({ label: t.label, yFrac: t.yFrac, color: t.color }))}
      resolveScrub={(xNorm) => {
        const targetDist = xNorm * maxDist;
        const pt = findNearestTrackPoint(points, targetDist);
        if (!pt) return null;
        const distKm = (pt.distance_m / 1000).toFixed(2);
        const hrText = pt.heart_rate_bpm != null ? `${Math.round(pt.heart_rate_bpm)} bpm` : "HR –";
        const paceText = pt.pace_sec_per_km != null && pt.pace_sec_per_km < 900 ? formatPace(pt.pace_sec_per_km) : "Pace –";
        const extras: string[] = [];
        if (pt.altitude_m != null) extras.push(`Elev ${Math.round(pt.altitude_m)}m`);
        if (pt.cadence_spm != null) extras.push(`${Math.round(pt.cadence_spm)} spm`);
        if (pt.power_w != null) extras.push(`${Math.round(pt.power_w)} W`);
        return {
          xFrac: toX(pt.distance_m) / W,
          primary: `${distKm} km · ${hrText} · ${paceText}`,
          secondary: extras.length > 0 ? extras.join(" · ") : undefined,
        };
      }}
      legend={
        <div className="chart-legend" style={{ marginTop: 0 }}>
          <span className="legend-item">
            <span className="legend-line" style={{ background: "var(--red)" }} /> Heart Rate (bpm)
          </span>
          <span className="legend-item">
            <span className="legend-line" style={{ background: "var(--accent-primary)" }} /> Pace (/km)
          </span>
          {vt1Bpm != null && (
            <span className="legend-item">
              <span className="legend-line" style={{ background: "var(--amber)" }} /> VT1 Ceiling ({vt1Bpm} bpm)
            </span>
          )}
        </div>
      }
    >
      {({ expanded, zoom, compact }) => {
        const useCompactBox = compact && !expanded;
        const svgW = useCompactBox ? 420 : W;
        const svgL = useCompactBox ? 44 : left;
        const svgR = useCompactBox ? 374 : right;
        const svgPlotW = svgR - svgL;
        const xFor = (distM: number) => svgL + (distM / maxDist) * svgPlotW;
        const axisFont = useCompactBox ? 13 : expanded && compact ? 12.5 : 10;
        const hrDrawPath = points
          .filter((p) => p.heart_rate_bpm != null && p.heart_rate_bpm > 30)
          .map((p, i) => `${i === 0 ? "M" : "L"}${xFor(p.distance_m).toFixed(1)},${toHrY(p.heart_rate_bpm!).toFixed(1)}`)
          .join(" ");
        const paceDrawPath = points
          .filter((p) => p.pace_sec_per_km != null && p.pace_sec_per_km > 90 && p.pace_sec_per_km < 900)
          .map((p, i) => `${i === 0 ? "M" : "L"}${xFor(p.distance_m).toFixed(1)},${toPaceY(p.pace_sec_per_km!).toFixed(1)}`)
          .join(" ");

        const stepKm = computeNiceKmStep(maxKm, expanded ? zoom : useCompactBox ? 0.7 : 1);
        const kmTicks: number[] = [0];
        for (let k = stepKm; k < maxKm - stepKm * 0.3; k += stepKm) {
          kmTicks.push(Number(k.toFixed(1)));
        }
        if (maxKm > 0.2) kmTicks.push(Number(maxKm.toFixed(1)));

        return (
          <svg
            viewBox={`0 0 ${svgW} ${H}`}
            style={{ width: "100%", height: "auto", minHeight: expanded ? 240 : undefined, display: "block" }}
          >
            <text x={svgL - 6} y={14} textAnchor="end" fontSize={axisFont} fontWeight={600} fill="var(--red)">
              bpm
            </text>
            <text x={svgR + 6} y={14} textAnchor="start" fontSize={axisFont} fontWeight={600} fill="var(--accent-primary)">
              /km
            </text>
            {leftTicks.map((t, idx) => (
              <g key={idx}>
                <line x1={svgL} y1={t.y} x2={svgR} y2={t.y} stroke="var(--border)" strokeDasharray="3 3" />
                <text x={svgL - 6} y={t.y + 4} textAnchor="end" fontSize={axisFont} fill="var(--red)" opacity={0.9}>
                  {t.label}
                </text>
                <text x={svgR + 6} y={rightTicks[idx].y + 4} textAnchor="start" fontSize={axisFont} fill="var(--accent-primary)" opacity={0.9}>
                  {rightTicks[idx].label}
                </text>
              </g>
            ))}
            {vt1Y != null && (
              <>
                <line x1={svgL} y1={vt1Y} x2={svgR} y2={vt1Y} stroke="var(--amber)" strokeDasharray="5 4" opacity={0.85} />
                <text x={svgL + 4} y={Math.max(top + 11, vt1Y - 4)} fontSize={Math.max(9.5, axisFont - 1)} fontWeight={600} fill="var(--amber)">
                  VT1 {vt1Bpm}
                </text>
              </>
            )}
            {kmTicks.map((kmVal, idx) => {
              const x = xFor(Math.min(maxDist, kmVal * 1000));
              const anchor = idx === 0 ? "start" : idx === kmTicks.length - 1 ? "end" : "middle";
              return (
                <g key={kmVal}>
                  <line x1={x} y1={top} x2={x} y2={bottom} stroke="var(--border)" strokeOpacity={0.45} />
                  <text x={x} y={209} textAnchor={anchor} fontSize={axisFont} fill="var(--muted)">
                    {kmVal === 0 ? "0" : `${kmVal} km`}
                  </text>
                </g>
              );
            })}
            {paceDrawPath && <path d={paceDrawPath} fill="none" stroke="var(--accent-primary)" strokeWidth={useCompactBox ? 2.2 : 2} opacity={0.84} />}
            {hrDrawPath && <path d={hrDrawPath} fill="none" stroke="var(--red)" strokeWidth={useCompactBox ? 2.2 : 2} />}
          </svg>
        );
      }}
    </ExpandableChart>
  );
}

function FitSecondaryChart({
  points,
  sportFamily = "running",
  useTimeAxis = false,
}: {
  points: FitTrackPoint[];
  sportFamily?: SportFamily;
  useTimeAxis?: boolean;
}) {
  const cadenceUnit = sportFamily === "cycling" ? "rpm" : "spm";
  const getT = (p: FitTrackPoint) => p.time_sec ?? p.timestamp_sec;
  const maxDist = Math.max(1, points[points.length - 1]?.distance_m ?? 1);
  const maxTime = Math.max(1, getT(points[points.length - 1] ?? { timestamp_sec: 1, distance_m: 0 }));
  const maxX = useTimeAxis ? maxTime : maxDist;
  const maxKm = maxDist / 1000;
  const alts = points.map((p) => p.altitude_m).filter((v): v is number => v != null);
  const cads = points.map((p) => p.cadence_spm).filter((v): v is number => v != null && v > 20);
  const pows = points.map((p) => p.power_w).filter((v): v is number => v != null && v > 0);

  if (alts.length < 2 && cads.length < 2 && pows.length < 2) {
    return null;
  }

  const W = 640;
  const H = 205;
  const left = 46;
  const right = 592;
  const top = 22;
  const bottom = 175;
  const plotW = right - left;
  const plotH = bottom - top;
  const xValOf = (p: FitTrackPoint) => (useTimeAxis ? getT(p) : p.distance_m);
  const toX = (val: number) => left + (val / maxX) * plotW;

  const hasAlt = alts.length >= 2 && !useTimeAxis;
  const hasCad = cads.length >= 2;
  const hasPow = pows.length >= 2;
  if (!hasAlt && !hasCad && !hasPow) {
    return null;
  }

  const minAlt = hasAlt ? Math.floor(Math.min(...alts) - 5) : 0;
  const maxAlt = hasAlt ? Math.max(minAlt + 10, Math.ceil(Math.max(...alts) + 5)) : 100;
  const toAltY = (alt: number) => bottom - ((alt - minAlt) / Math.max(1, maxAlt - minAlt)) * plotH;

  const minCad = hasCad ? Math.max(30, Math.floor((Math.min(...cads) - 10) / 5) * 5) : 70;
  const maxCad = hasCad ? Math.max(minCad + 20, Math.ceil((Math.max(...cads) + 10) / 5) * 5) : 130;
  const toCadY = (cad: number) => bottom - ((cad - minCad) / Math.max(1, maxCad - minCad)) * plotH;

  const minPow = hasPow ? Math.max(0, Math.floor((Math.min(...pows) - 20) / 10) * 10) : 100;
  const maxPow = hasPow ? Math.max(minPow + 40, Math.ceil((Math.max(...pows) + 20) / 10) * 10) : 400;
  const toPowY = (pow: number) => bottom - ((pow - minPow) / Math.max(1, maxPow - minPow)) * plotH;

  const altPts = points.filter((p) => p.altitude_m != null);

  const fractions = [0, 0.25, 0.5, 0.75, 1];
  const leftTicks = fractions.map((f) => {
    const val = hasAlt
      ? Math.round(minAlt + f * (maxAlt - minAlt))
      : hasCad
      ? Math.round(minCad + f * (maxCad - minCad))
      : Math.round(minPow + f * (maxPow - minPow));
    const y = bottom - f * plotH;
    return {
      label: hasAlt ? `${val}m` : `${val}`,
      y,
      yFrac: y / H,
      color: hasAlt ? "var(--chart-teal)" : hasCad ? "var(--chart-indigo)" : "var(--amber)",
    };
  });

  const rightTicks =
    hasPow || (hasAlt && hasCad)
      ? fractions.map((f) => {
          const val = hasPow
            ? Math.round(minPow + f * (maxPow - minPow))
            : Math.round(minCad + f * (maxCad - minCad));
          const y = bottom - f * plotH;
          return {
            label: hasPow ? `${val}W` : `${val}`,
            y,
            yFrac: y / H,
            color: hasPow ? "var(--amber)" : "var(--chart-indigo)",
          };
        })
      : undefined;

  const titleParts = [
    hasAlt ? "Elevation" : null,
    hasCad ? "Cadence" : null,
    hasPow ? "Power" : null,
  ].filter(Boolean);
  const axisWord = useTimeAxis ? "Time" : "Distance";

  return (
    <div className="card">
      <div className="card-header" style={{ marginBottom: 8 }}>
        <div>
          <h3 style={{ margin: 0 }}>{titleParts.join(" · ")} across {axisWord}</h3>
          <div className="muted" style={{ fontSize: 12 }}>
            Tap chart to expand, zoom X-axis, or scrub samples
          </div>
        </div>
      </div>
      <ExpandableChart
        title={`${titleParts.join(" · ")} across ${axisWord}`}
        subtitle={useTimeAxis ? formatElapsedAxis(maxTime) : `${maxKm.toFixed(2)} km`}
        plotLeftFrac={left / W}
        plotRightFrac={right / W}
        leftAxis={leftTicks.map((t) => ({ label: t.label, yFrac: t.yFrac, color: t.color }))}
        rightAxis={rightTicks?.map((t) => ({ label: t.label, yFrac: t.yFrac, color: t.color }))}
        resolveScrub={(xNorm) => {
          const pt = useTimeAxis
            ? findNearestTrackPointByTime(points, xNorm * maxTime)
            : findNearestTrackPoint(points, xNorm * maxDist);
          if (!pt) return null;
          const parts: string[] = [
            useTimeAxis ? formatElapsedAxis(getT(pt)) : `${(pt.distance_m / 1000).toFixed(2)} km`,
          ];
          if (hasAlt && pt.altitude_m != null) parts.push(`Elev ${Math.round(pt.altitude_m)} m`);
          if (pt.cadence_spm != null) parts.push(`${Math.round(pt.cadence_spm)} ${cadenceUnit}`);
          if (pt.power_w != null) parts.push(`${Math.round(pt.power_w)} W`);
          return {
            xFrac: toX(xValOf(pt)) / W,
            primary: parts.join(" · "),
          };
        }}
        legend={
          <div className="chart-legend" style={{ marginTop: 0 }}>
            {hasAlt && (
              <span className="legend-item">
                <span className="legend-swatch" style={{ background: "var(--chart-teal)", opacity: 0.45 }} /> Elevation (m)
              </span>
            )}
            {hasCad && (
              <span className="legend-item">
                <span className="legend-line" style={{ background: "var(--chart-indigo)" }} /> Cadence ({cadenceUnit})
              </span>
            )}
            {hasPow && (
              <span className="legend-item">
                <span className="legend-line" style={{ background: "var(--amber)" }} /> Power (W)
              </span>
            )}
          </div>
        }
      >
        {({ expanded, zoom, compact }) => {
          const useCompactBox = compact && !expanded;
          const svgW = useCompactBox ? 420 : W;
          const svgL = useCompactBox ? 44 : left;
          const svgR = useCompactBox ? 374 : right;
          const svgPlotW = svgR - svgL;
          const xFor = (val: number) => svgL + (val / maxX) * svgPlotW;
          const axisFont = useCompactBox ? 13 : expanded && compact ? 12.5 : 10;

          const altDrawLine = hasAlt
            ? altPts.map((p, i) => `${i === 0 ? "M" : "L"}${xFor(xValOf(p)).toFixed(1)},${toAltY(p.altitude_m!).toFixed(1)}`).join(" ")
            : "";
          const altDrawArea =
            hasAlt && altPts.length >= 2
              ? `${altDrawLine} L${xFor(xValOf(altPts[altPts.length - 1])).toFixed(1)},${bottom} L${xFor(xValOf(altPts[0])).toFixed(1)},${bottom} Z`
              : "";
          const cadDrawLine = hasCad
            ? points
                .filter((p) => p.cadence_spm != null && p.cadence_spm > 20)
                .map((p, i) => `${i === 0 ? "M" : "L"}${xFor(xValOf(p)).toFixed(1)},${toCadY(p.cadence_spm!).toFixed(1)}`)
                .join(" ")
            : "";
          const powDrawLine = hasPow
            ? points
                .filter((p) => p.power_w != null && p.power_w > 0)
                .map((p, i) => `${i === 0 ? "M" : "L"}${xFor(xValOf(p)).toFixed(1)},${toPowY(p.power_w!).toFixed(1)}`)
                .join(" ")
            : "";

          const xTicks = useTimeAxis
            ? (() => {
                const step = computeNiceTimeStepSec(maxTime, expanded ? zoom : useCompactBox ? 0.7 : 1);
                const out = [0];
                for (let t = step; t < maxTime - step * 0.3; t += step) out.push(t);
                if (maxTime > 30) out.push(maxTime);
                return out.map((t) => ({ val: t, label: t === 0 ? "0:00" : formatElapsedAxis(t) }));
              })()
            : (() => {
                const stepKm = computeNiceKmStep(maxKm, expanded ? zoom : useCompactBox ? 0.7 : 1);
                const out = [0];
                for (let k = stepKm; k < maxKm - stepKm * 0.3; k += stepKm) out.push(Number(k.toFixed(1)));
                if (maxKm > 0.2) out.push(Number(maxKm.toFixed(1)));
                return out.map((k) => ({ val: Math.min(maxDist, k * 1000), label: k === 0 ? "0" : `${k} km` }));
              })();

          return (
            <svg
              viewBox={`0 0 ${svgW} ${H}`}
              style={{ width: "100%", height: "auto", minHeight: expanded ? 220 : undefined, display: "block" }}
            >
              <text x={svgL - 6} y={14} textAnchor="end" fontSize={axisFont} fontWeight={600} fill={leftTicks[0].color}>
                {hasAlt ? "m" : hasCad ? cadenceUnit : "W"}
              </text>
              {rightTicks && (
                <text x={svgR + 6} y={14} textAnchor="start" fontSize={axisFont} fontWeight={600} fill={rightTicks[0].color}>
                  {hasPow ? "W" : cadenceUnit}
                </text>
              )}
              {leftTicks.map((t, idx) => (
                <g key={idx}>
                  <line x1={svgL} y1={t.y} x2={svgR} y2={t.y} stroke="var(--border)" strokeDasharray="3 3" />
                  <text x={svgL - 6} y={t.y + 4} textAnchor="end" fontSize={axisFont} fill={t.color} opacity={0.9}>
                    {t.label}
                  </text>
                  {rightTicks && (
                    <text x={svgR + 6} y={rightTicks[idx].y + 4} textAnchor="start" fontSize={axisFont} fill={rightTicks[idx].color} opacity={0.9}>
                      {rightTicks[idx].label}
                    </text>
                  )}
                </g>
              ))}
              {xTicks.map((tick, idx) => {
                const x = xFor(tick.val);
                const anchor = idx === 0 ? "start" : idx === xTicks.length - 1 ? "end" : "middle";
                return (
                  <g key={`${tick.val}-${idx}`}>
                    <line x1={x} y1={top} x2={x} y2={bottom} stroke="var(--border)" strokeOpacity={0.45} />
                    <text x={x} y={196} textAnchor={anchor} fontSize={axisFont} fill="var(--muted)">
                      {tick.label}
                    </text>
                  </g>
                );
              })}
              {altDrawArea && <path d={altDrawArea} fill="var(--chart-teal)" opacity={0.18} />}
              {altDrawLine && <path d={altDrawLine} fill="none" stroke="var(--chart-teal)" strokeWidth="1.8" />}
              {cadDrawLine && <path d={cadDrawLine} fill="none" stroke="var(--chart-indigo)" strokeWidth="1.8" opacity={0.85} />}
              {powDrawLine && <path d={powDrawLine} fill="none" stroke="var(--amber)" strokeWidth="1.8" opacity={0.9} />}
            </svg>
          );
        }}
      </ExpandableChart>
    </div>
  );
}

function SparklineSvg({
  values,
  color,
  bandLow,
  bandHigh,
  unit,
}: {
  values: number[];
  color: string;
  bandLow?: number | null;
  bandHigh?: number | null;
  unit?: string;
}) {
  if (values.length < 2) {
    return (
      <div
        style={{
          height: 36,
          display: "flex",
          alignItems: "center",
          fontSize: 11.5,
          color: "var(--muted)",
        }}
      >
        {values.length === 1
          ? `Latest: ${values[0]}${unit ? ` ${unit}` : ""}`
          : "Waiting for multi-day trend"}
      </div>
    );
  }
  const w = 220;
  const h = 40;
  const pad = 4;
  const allVals = [...values];
  if (bandLow != null) allVals.push(bandLow);
  if (bandHigh != null) allVals.push(bandHigh);
  const min = Math.min(...allVals);
  const max = Math.max(...allVals);
  const span = Math.max(1e-3, max - min);
  const toY = (v: number) => h - pad - ((v - min) / span) * (h - pad * 2);

  const pts = values.map((v, i) => {
    const x = pad + (i / (values.length - 1)) * (w - pad * 2);
    const y = toY(v);
    return { x, y };
  });
  const lineD = pts
    .map((p, i) => `${i === 0 ? "M" : "L"}${p.x.toFixed(1)},${p.y.toFixed(1)}`)
    .join(" ");
  const areaD = `${lineD} L${pts[pts.length - 1].x.toFixed(1)},${(h - pad).toFixed(1)} L${pts[0].x.toFixed(1)},${(h - pad).toFixed(1)} Z`;

  const bandTop = bandHigh != null ? toY(bandHigh) : null;
  const bandBottom = bandLow != null ? toY(bandLow) : null;
  const last = pts[pts.length - 1];

  return (
    <svg viewBox={`0 0 ${w} ${h}`} className="bio-sparkline" style={{ height: 40 }}>
      {bandTop != null && bandBottom != null && bandBottom >= bandTop && (
        <rect
          x={pad}
          y={bandTop}
          width={w - pad * 2}
          height={Math.max(2, bandBottom - bandTop)}
          rx={2}
          fill={color}
          opacity={0.14}
        />
      )}
      <path d={areaD} fill={color} opacity={0.14} />
      <path d={lineD} fill="none" stroke={color} strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" />
      <circle cx={last.x} cy={last.y} r="3" fill={color} />
    </svg>
  );
}

function BodyBatteryChartSvg({
  series,
  fallbackLevel,
}: {
  series: BodyBatteryPoint[] | null;
  fallbackLevel: number | null;
}) {
  if (!series || series.length < 2) {
    const pct = fallbackLevel != null ? Math.min(100, Math.max(0, fallbackLevel)) : 0;
    return (
      <div>
        <div className="envelope-bar-track" style={{ height: 8, marginTop: 6, marginBottom: 4 }}>
          <div className="envelope-bar-fill" style={{ width: `${pct}%` }} />
        </div>
        <div className="bio-subtext">
          {fallbackLevel != null ? "Intraday curve syncs on next refresh" : "No Body Battery synced yet"}
        </div>
      </div>
    );
  }

  const w = 240;
  const h = 54;
  const padX = 4;
  const padY = 5;
  const minTs = series[0].timestamp_ms;
  const maxTs = series[series.length - 1].timestamp_ms;
  const tsSpan = Math.max(1, maxTs - minTs);

  const pts = series.map((p) => {
    const x = padX + ((p.timestamp_ms - minTs) / tsSpan) * (w - padX * 2);
    const clamped = Math.min(100, Math.max(0, p.level));
    const y = h - padY - (clamped / 100) * (h - padY * 2);
    return { x, y };
  });
  const lineD = pts
    .map((p, i) => `${i === 0 ? "M" : "L"}${p.x.toFixed(1)},${p.y.toFixed(1)}`)
    .join(" ");
  const areaD = `${lineD} L${pts[pts.length - 1].x.toFixed(1)},${(h - padY).toFixed(1)} L${pts[0].x.toFixed(1)},${(h - padY).toFixed(1)} Z`;
  const last = pts[pts.length - 1];

  return (
    <div>
      <svg viewBox={`0 0 ${w} ${h}`} className="bio-sparkline" style={{ height: 52 }}>
        <defs>
          <linearGradient id="bbAreaGrad" x1="0" y1="0" x2="0" y2="1">
            <stop offset="0%" stopColor="var(--accent-primary)" stopOpacity="0.34" />
            <stop offset="100%" stopColor="var(--accent-primary)" stopOpacity="0.03" />
          </linearGradient>
        </defs>
        <line x1={padX} y1={h / 2} x2={w - padX} y2={h / 2} stroke="var(--border)" strokeDasharray="3 3" strokeWidth="1" />
        <path d={areaD} fill="url(#bbAreaGrad)" />
        <path
          d={lineD}
          fill="none"
          stroke="var(--accent-primary)"
          strokeWidth="2"
          strokeLinecap="round"
          strokeLinejoin="round"
        />
        <circle cx={last.x} cy={last.y} r="4.5" fill="var(--accent-primary)" opacity={0.25} />
        <circle cx={last.x} cy={last.y} r="2.6" fill="var(--accent-primary)" />
      </svg>
      <div className="bio-subtext" style={{ display: "flex", justifyContent: "space-between", fontSize: 10.5 }}>
        <span>00:00</span>
        <span>12:00</span>
        <span>now</span>
      </div>
    </div>
  );
}
