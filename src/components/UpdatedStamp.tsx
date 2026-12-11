import { formatUpdatedTimestamp } from "../utils/formatTimestamp";

export function UpdatedStamp({
  iso,
  prefix,
  className,
}: {
  iso?: string | null;
  prefix?: string;
  className?: string;
}) {
  const formatted = formatUpdatedTimestamp(iso);
  if (!formatted) return null;
  return (
    <span
      className={className ? `updated-stamp ${className}` : "updated-stamp"}
      title={formatted.title}
    >
      {prefix ? `${prefix}${formatted.label}` : formatted.label}
    </span>
  );
}
