const SHORT_MONTHS = [
  "Jan",
  "Feb",
  "Mar",
  "Apr",
  "May",
  "Jun",
  "Jul",
  "Aug",
  "Sep",
  "Oct",
  "Nov",
  "Dec",
];

export interface FormattedUpdatedTimestamp {
  label: string;
  title: string;
}

function pad2(value: number): string {
  return value < 10 ? `0${value}` : `${value}`;
}

/**
 * Formats an ISO-8601 / RFC-3339 timestamp into the shared display spec:
 * - Same local calendar day as `now`: `Updated HH:mm` (24-hour local time)
 * - Older (or different) calendar day: `Updated d MMM, HH:mm`
 * - Missing/invalid input: `null` (render nothing)
 */
export function formatUpdatedTimestamp(
  iso?: string | null,
  now: Date = new Date()
): FormattedUpdatedTimestamp | null {
  if (!iso) return null;
  const trimmed = iso.trim();
  if (!trimmed) return null;

  const parsed = new Date(trimmed);
  if (Number.isNaN(parsed.getTime())) return null;

  const year = parsed.getFullYear();
  const month = parsed.getMonth();
  const day = parsed.getDate();
  const hh = pad2(parsed.getHours());
  const mm = pad2(parsed.getMinutes());
  const ss = pad2(parsed.getSeconds());

  const sameDay =
    year === now.getFullYear() &&
    month === now.getMonth() &&
    day === now.getDate();

  const monthName = SHORT_MONTHS[month] ?? "";
  const label = sameDay
    ? `Updated ${hh}:${mm}`
    : `Updated ${day} ${monthName}, ${hh}:${mm}`;
  const title = `${day} ${monthName} ${year}, ${hh}:${mm}:${ss}`;

  return { label, title };
}
