import { Fragment, useMemo, type ReactNode } from "react";

interface CoachMarkdownProps {
  content: string;
  className?: string;
}

type TableAlign = "left" | "center" | "right";

interface ListItemNode {
  content: string;
  children: ListNode[];
}

interface ListNode {
  ordered: boolean;
  start: number;
  items: ListItemNode[];
}

const HEADING_RE = /^(#{1,6})\s+(.+?)(?:\s+#+)?$/;
const HR_RE = /^\s*(?:([-*_])\s*){3,}$/;
const FENCE_RE = /^\s*(```|~~~)\s*([^\s`~]*)\s*$/;
const UNORDERED_LI_RE = /^(\s*)([-*+])\s+(.*)$/;
const ORDERED_LI_RE = /^(\s*)(\d{1,9})([.)])\s+(.*)$/;
const TABLE_SEP_RE = /^\|?\s*:?-{2,}:?\s*(\|\s*:?-{2,}:?\s*)*\|?$/;

function sanitizeHref(raw: string): string | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  if (/^(https?:|mailto:)/i.test(trimmed)) {
    return trimmed;
  }
  return null;
}

function unescapeInline(text: string): string {
  return text.replace(/\\([\\`*_{}[\]()#+\-.!|>~])/g, "$1");
}

function findClosingDelimiter(
  text: string,
  startIdx: number,
  delim: string,
  requireWordBoundaryEnd = false
): number {
  let i = startIdx;
  while (i <= text.length - delim.length) {
    if (text[i] === "\\") {
      i += 2;
      continue;
    }
    if (text[i] === "`") {
      // Skip inline code span while searching for emphasis closing delimiter
      const tickMatch = text.slice(i).match(/^`+/);
      if (tickMatch) {
        const ticks = tickMatch[0];
        const closeTick = text.indexOf(ticks, i + ticks.length);
        if (closeTick !== -1) {
          i = closeTick + ticks.length;
          continue;
        }
      }
    }
    if (text.startsWith(delim, i)) {
      const prevChar = i > 0 ? text[i - 1] : "";
      if (!/\s/.test(prevChar)) {
        if (requireWordBoundaryEnd) {
          const nextChar = text[i + delim.length] ?? "";
          if (!nextChar || !/[A-Za-z0-9]/.test(nextChar)) {
            return i;
          }
        } else {
          return i;
        }
      }
    }
    i += 1;
  }
  return -1;
}

function renderInlineMarkdown(text: string, keyPrefix = "in"): ReactNode[] {
  const nodes: ReactNode[] = [];
  let buf = "";
  let i = 0;
  let k = 0;

  const flushBuf = () => {
    if (buf) {
      nodes.push(<Fragment key={`${keyPrefix}-t-${k++}`}>{buf}</Fragment>);
      buf = "";
    }
  };

  while (i < text.length) {
    const ch = text[i];

    // 1. Backslash escape
    if (ch === "\\" && i + 1 < text.length && /[\\`*_{}[\]()#+\-.!|>~]/.test(text[i + 1])) {
      buf += text[i + 1];
      i += 2;
      continue;
    }

    // 2. Inline code span (`...` or ``...``)
    if (ch === "`") {
      const tickMatch = text.slice(i).match(/^`+/);
      const ticks = tickMatch ? tickMatch[0] : "`";
      const closeIdx = text.indexOf(ticks, i + ticks.length);
      if (closeIdx !== -1) {
        flushBuf();
        let codeBody = text.slice(i + ticks.length, closeIdx);
        if (codeBody.length >= 2 && codeBody.startsWith(" ") && codeBody.endsWith(" ") && codeBody.trim().length > 0) {
          codeBody = codeBody.slice(1, -1);
        }
        nodes.push(<code key={`${keyPrefix}-c-${k++}`}>{codeBody}</code>);
        i = closeIdx + ticks.length;
        continue;
      }
    }

    // 3. Markdown link [label](url)
    if (ch === "[") {
      const closeBracket = findMatchingBracket(text, i);
      if (closeBracket !== -1 && text[closeBracket + 1] === "(") {
        const closeParen = findClosingParen(text, closeBracket + 2);
        if (closeParen !== -1) {
          const label = text.slice(i + 1, closeBracket);
          const rawTarget = text.slice(closeBracket + 2, closeParen).trim();
          const urlPart = rawTarget.replace(/^<([^>]+)>$/, "$1").split(/\s+/)[0] ?? "";
          const safeHref = sanitizeHref(urlPart);
          flushBuf();
          if (safeHref) {
            nodes.push(
              <a
                key={`${keyPrefix}-a-${k++}`}
                href={safeHref}
                target="_blank"
                rel="noopener noreferrer"
              >
                {renderInlineMarkdown(label, `${keyPrefix}-a-${k}`)}
              </a>
            );
          } else {
            nodes.push(
              <Fragment key={`${keyPrefix}-at-${k++}`}>
                [{renderInlineMarkdown(label, `${keyPrefix}-at-${k}`)}]({urlPart})
              </Fragment>
            );
          }
          i = closeParen + 1;
          continue;
        }
      }
    }

    // 4. Autolink https://... or http://...
    if (
      (ch === "h" || ch === "H") &&
      (i === 0 || /[\s(<>]/.test(text[i - 1])) &&
      /^https?:\/\/[^\s<>()]+/i.test(text.slice(i))
    ) {
      const m = text.slice(i).match(/^https?:\/\/[^\s<>()]+/i);
      if (m) {
        let url = m[0];
        let trailing = "";
        while (/[.,;:!?'"\]]$/.test(url)) {
          trailing = url[url.length - 1] + trailing;
          url = url.slice(0, -1);
        }
        const safeHref = sanitizeHref(url);
        if (safeHref) {
          flushBuf();
          nodes.push(
            <a
              key={`${keyPrefix}-auto-${k++}`}
              href={safeHref}
              target="_blank"
              rel="noopener noreferrer"
            >
              {url}
            </a>
          );
          if (trailing) buf += trailing;
          i += m[0].length;
          continue;
        }
      }
    }

    // 5. Bold + italic ***...***
    if (text.startsWith("***", i) && text[i + 3] && !/\s/.test(text[i + 3])) {
      const closeIdx = findClosingDelimiter(text, i + 3, "***");
      if (closeIdx > i + 3) {
        flushBuf();
        const inner = text.slice(i + 3, closeIdx);
        nodes.push(
          <strong key={`${keyPrefix}-bi-${k++}`}>
            <em>{renderInlineMarkdown(inner, `${keyPrefix}-bi-${k}`)}</em>
          </strong>
        );
        i = closeIdx + 3;
        continue;
      }
    }

    // 6. Bold **...**
    if (text.startsWith("**", i) && text[i + 2] && !/\s/.test(text[i + 2])) {
      const closeIdx = findClosingDelimiter(text, i + 2, "**");
      if (closeIdx > i + 2) {
        flushBuf();
        const inner = text.slice(i + 2, closeIdx);
        nodes.push(
          <strong key={`${keyPrefix}-b-${k++}`}>
            {renderInlineMarkdown(inner, `${keyPrefix}-b-${k}`)}
          </strong>
        );
        i = closeIdx + 2;
        continue;
      }
    }

    // 7. Bold __...__ (word-bounded so identifiers with __ aren't split)
    if (
      text.startsWith("__", i) &&
      (i === 0 || !/[A-Za-z0-9]/.test(text[i - 1])) &&
      text[i + 2] &&
      !/\s/.test(text[i + 2])
    ) {
      const closeIdx = findClosingDelimiter(text, i + 2, "__", true);
      if (closeIdx > i + 2) {
        flushBuf();
        const inner = text.slice(i + 2, closeIdx);
        nodes.push(
          <strong key={`${keyPrefix}-ub-${k++}`}>
            {renderInlineMarkdown(inner, `${keyPrefix}-ub-${k}`)}
          </strong>
        );
        i = closeIdx + 2;
        continue;
      }
    }

    // 8. Strikethrough ~~...~~
    if (text.startsWith("~~", i) && text[i + 2] && !/\s/.test(text[i + 2])) {
      const closeIdx = findClosingDelimiter(text, i + 2, "~~");
      if (closeIdx > i + 2) {
        flushBuf();
        const inner = text.slice(i + 2, closeIdx);
        nodes.push(
          <del key={`${keyPrefix}-del-${k++}`}>
            {renderInlineMarkdown(inner, `${keyPrefix}-del-${k}`)}
          </del>
        );
        i = closeIdx + 2;
        continue;
      }
    }

    // 9. Italic *...*
    if (ch === "*" && !text.startsWith("**", i) && text[i + 1] && !/\s/.test(text[i + 1])) {
      const closeIdx = findClosingDelimiter(text, i + 1, "*");
      if (closeIdx > i + 1) {
        flushBuf();
        const inner = text.slice(i + 1, closeIdx);
        nodes.push(
          <em key={`${keyPrefix}-em-${k++}`}>
            {renderInlineMarkdown(inner, `${keyPrefix}-em-${k}`)}
          </em>
        );
        i = closeIdx + 1;
        continue;
      }
    }

    // 10. Italic _..._ (word-bounded so snake_case like hr_ceiling_bpm stays literal)
    if (
      ch === "_" &&
      !text.startsWith("__", i) &&
      (i === 0 || !/[A-Za-z0-9]/.test(text[i - 1])) &&
      text[i + 1] &&
      !/\s/.test(text[i + 1])
    ) {
      const closeIdx = findClosingDelimiter(text, i + 1, "_", true);
      if (closeIdx > i + 1) {
        flushBuf();
        const inner = text.slice(i + 1, closeIdx);
        nodes.push(
          <em key={`${keyPrefix}-uem-${k++}`}>
            {renderInlineMarkdown(inner, `${keyPrefix}-uem-${k}`)}
          </em>
        );
        i = closeIdx + 1;
        continue;
      }
    }

    buf += ch;
    i += 1;
  }

  flushBuf();
  return nodes;
}

function findMatchingBracket(text: string, openIdx: number): number {
  let depth = 0;
  for (let i = openIdx; i < text.length; i++) {
    if (text[i] === "\\") {
      i += 1;
      continue;
    }
    if (text[i] === "[") depth += 1;
    else if (text[i] === "]") {
      depth -= 1;
      if (depth === 0) return i;
    }
  }
  return -1;
}

function findClosingParen(text: string, startIdx: number): number {
  let depth = 1;
  for (let i = startIdx; i < text.length; i++) {
    if (text[i] === "\\") {
      i += 1;
      continue;
    }
    if (text[i] === "(") depth += 1;
    else if (text[i] === ")") {
      depth -= 1;
      if (depth === 0) return i;
    }
  }
  return -1;
}

function splitTableRow(row: string): string[] {
  let s = row.trim();
  if (s.startsWith("|")) s = s.slice(1);
  if (s.endsWith("|") && !s.endsWith("\\|")) s = s.slice(0, -1);

  const cells: string[] = [];
  let cur = "";
  let inCode = false;

  for (let i = 0; i < s.length; i++) {
    const ch = s[i];
    if (ch === "\\" && i + 1 < s.length && s[i + 1] === "|") {
      cur += "|";
      i += 1;
      continue;
    }
    if (ch === "`") {
      inCode = !inCode;
      cur += ch;
      continue;
    }
    if (ch === "|" && !inCode) {
      cells.push(cur.trim());
      cur = "";
      continue;
    }
    cur += ch;
  }
  cells.push(cur.trim());
  return cells;
}

function parseTableAlignments(sepRow: string): TableAlign[] {
  return splitTableRow(sepRow).map((cell) => {
    const t = cell.trim();
    const left = t.startsWith(":");
    const right = t.endsWith(":");
    if (left && right) return "center";
    if (right) return "right";
    return "left";
  });
}

function matchListLine(line: string): {
  indent: number;
  ordered: boolean;
  start: number;
  content: string;
} | null {
  if (HR_RE.test(line)) return null;
  const uMatch = line.match(UNORDERED_LI_RE);
  if (uMatch) {
    return {
      indent: uMatch[1].replace(/\t/g, "  ").length,
      ordered: false,
      start: 1,
      content: uMatch[3],
    };
  }
  const oMatch = line.match(ORDERED_LI_RE);
  if (oMatch) {
    return {
      indent: oMatch[1].replace(/\t/g, "  ").length,
      ordered: true,
      start: parseInt(oMatch[2], 10) || 1,
      content: oMatch[4],
    };
  }
  return null;
}

function parseListBlock(
  lines: string[],
  startIdx: number,
  baseIndent: number,
  ordered: boolean,
  firstNumber: number
): { node: ListNode; nextIdx: number } {
  const items: ListItemNode[] = [];
  let i = startIdx;

  while (i < lines.length) {
    const line = lines[i];
    if (!line.trim()) {
      // Blank line ends list unless another list item at same/greater indent follows
      const nextNonBlank = findNextNonBlank(lines, i + 1);
      if (nextNonBlank === -1) break;
      const nextLi = matchListLine(lines[nextNonBlank]);
      if (!nextLi || nextLi.indent < baseIndent || (nextLi.indent === baseIndent && nextLi.ordered !== ordered)) {
        break;
      }
      i = nextNonBlank;
      continue;
    }

    const li = matchListLine(line);
    if (!li) break;
    if (li.indent < baseIndent) break;
    if (li.indent === baseIndent && li.ordered !== ordered) break;

    if (li.indent > baseIndent && items.length > 0) {
      const nested = parseListBlock(lines, i, li.indent, li.ordered, li.start);
      items[items.length - 1].children.push(nested.node);
      i = nested.nextIdx;
      continue;
    }

    const textParts = [li.content];
    i += 1;

    // Collect wrapped continuation lines belonging to this list item
    while (i < lines.length) {
      const cont = lines[i];
      if (!cont.trim()) break;
      if (matchListLine(cont) || FENCE_RE.test(cont) || HEADING_RE.test(cont.trim()) || HR_RE.test(cont) || cont.trim().startsWith(">")) {
        break;
      }
      textParts.push(cont.trim());
      i += 1;
    }

    items.push({ content: textParts.join(" "), children: [] });
  }

  return {
    node: { ordered, start: firstNumber, items },
    nextIdx: i,
  };
}

function findNextNonBlank(lines: string[], startIdx: number): number {
  for (let i = startIdx; i < lines.length; i++) {
    if (lines[i].trim()) return i;
  }
  return -1;
}

function renderListNode(node: ListNode, keyPrefix: string): ReactNode {
  const children = node.items.map((item, idx) => (
    <li key={`${keyPrefix}-li-${idx}`}>
      {renderInlineMarkdown(item.content, `${keyPrefix}-li-${idx}`)}
      {item.children.map((child, ci) => renderListNode(child, `${keyPrefix}-li-${idx}-sub-${ci}`))}
    </li>
  ));

  if (node.ordered) {
    return (
      <ol key={keyPrefix} start={node.start !== 1 ? node.start : undefined}>
        {children}
      </ol>
    );
  }
  return <ul key={keyPrefix}>{children}</ul>;
}

function isBlockStarter(lines: string[], idx: number): boolean {
  const line = lines[idx];
  const trimmed = line.trim();
  if (!trimmed) return true;
  if (FENCE_RE.test(line)) return true;
  if (HR_RE.test(line)) return true;
  if (HEADING_RE.test(trimmed)) return true;
  if (trimmed.startsWith(">")) return true;
  if (matchListLine(line)) return true;
  if (
    trimmed.includes("|") &&
    idx + 1 < lines.length &&
    TABLE_SEP_RE.test(lines[idx + 1].trim())
  ) {
    return true;
  }
  return false;
}

function parseMarkdownBlocks(markdown: string, keyPrefix = "md"): ReactNode[] {
  const lines = markdown.replace(/\r\n?/g, "\n").split("\n");
  const blocks: ReactNode[] = [];
  let i = 0;

  while (i < lines.length) {
    const raw = lines[i];
    const trimmed = raw.trim();

    if (!trimmed) {
      i += 1;
      continue;
    }

    // 1. Fenced code block (supports unclosed fence while streaming)
    const fenceMatch = raw.match(FENCE_RE);
    if (fenceMatch) {
      const fenceDelim = fenceMatch[1];
      const lang = fenceMatch[2].trim();
      const codeLines: string[] = [];
      i += 1;
      while (i < lines.length) {
        const closeMatch = lines[i].match(/^\s*(```|~~~)\s*$/);
        if (closeMatch && closeMatch[1].startsWith(fenceDelim[0]) && closeMatch[1].length >= fenceDelim.length) {
          i += 1;
          break;
        }
        codeLines.push(lines[i]);
        i += 1;
      }
      blocks.push(
        <div key={`${keyPrefix}-code-${i}`} className="coach-md-code-wrap">
          {lang && <div className="coach-md-code-lang">{lang}</div>}
          <pre className="coach-md-pre">
            <code>{codeLines.join("\n")}</code>
          </pre>
        </div>
      );
      continue;
    }

    // 2. Horizontal rule (---, ***, ___)
    if (HR_RE.test(raw)) {
      blocks.push(<hr key={`${keyPrefix}-hr-${i}`} className="coach-md-hr" />);
      i += 1;
      continue;
    }

    // 3. ATX Heading (# ... ######)
    const headingMatch = trimmed.match(HEADING_RE);
    if (headingMatch) {
      const level = headingMatch[1].length;
      const headingContent = renderInlineMarkdown(
        unescapeInline(headingMatch[2]),
        `${keyPrefix}-h-${i}`
      );
      if (level === 1) {
        blocks.push(<h1 key={`${keyPrefix}-h-${i}`}>{headingContent}</h1>);
      } else if (level === 2) {
        blocks.push(<h2 key={`${keyPrefix}-h-${i}`}>{headingContent}</h2>);
      } else if (level === 3) {
        blocks.push(<h3 key={`${keyPrefix}-h-${i}`}>{headingContent}</h3>);
      } else {
        blocks.push(<h4 key={`${keyPrefix}-h-${i}`}>{headingContent}</h4>);
      }
      i += 1;
      continue;
    }

    // 4. Blockquote
    if (trimmed.startsWith(">")) {
      const quoteLines: string[] = [];
      while (i < lines.length && lines[i].trim().startsWith(">")) {
        quoteLines.push(lines[i].trim().replace(/^>\s?/, ""));
        i += 1;
      }
      blocks.push(
        <blockquote key={`${keyPrefix}-q-${i}`}>
          {parseMarkdownBlocks(quoteLines.join("\n"), `${keyPrefix}-q-${i}`)}
        </blockquote>
      );
      continue;
    }

    // 5. GFM Pipe Table (requires header + separator row)
    if (
      trimmed.includes("|") &&
      i + 1 < lines.length &&
      TABLE_SEP_RE.test(lines[i + 1].trim())
    ) {
      const headerCells = splitTableRow(trimmed);
      const alignments = parseTableAlignments(lines[i + 1].trim());
      i += 2;
      const bodyRows: string[][] = [];
      while (i < lines.length) {
        const rowTrimmed = lines[i].trim();
        if (!rowTrimmed || !rowTrimmed.includes("|") || HR_RE.test(lines[i])) break;
        bodyRows.push(splitTableRow(rowTrimmed));
        i += 1;
      }
      const colCount = Math.max(headerCells.length, ...bodyRows.map((r) => r.length));
      blocks.push(
        <div key={`${keyPrefix}-tbl-${i}`} className="md-table-wrap">
          <table>
            <thead>
              <tr>
                {Array.from({ length: colCount }, (_, ci) => (
                  <th
                    key={ci}
                    style={alignments[ci] && alignments[ci] !== "left" ? { textAlign: alignments[ci] } : undefined}
                  >
                    {renderInlineMarkdown(headerCells[ci] ?? "", `${keyPrefix}-th-${i}-${ci}`)}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {bodyRows.map((row, ri) => (
                <tr key={ri}>
                  {Array.from({ length: colCount }, (_, ci) => (
                    <td
                      key={ci}
                      style={alignments[ci] && alignments[ci] !== "left" ? { textAlign: alignments[ci] } : undefined}
                    >
                      {renderInlineMarkdown(row[ci] ?? "", `${keyPrefix}-td-${i}-${ri}-${ci}`)}
                    </td>
                  ))}
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      );
      continue;
    }

    // 6. Ordered or Unordered list (with nested sublist support)
    const listStart = matchListLine(raw);
    if (listStart) {
      const parsed = parseListBlock(lines, i, listStart.indent, listStart.ordered, listStart.start);
      blocks.push(renderListNode(parsed.node, `${keyPrefix}-list-${i}`));
      i = parsed.nextIdx;
      continue;
    }

    // 7. Paragraph (preserve soft line breaks inside a paragraph block)
    const paraLines: string[] = [raw.trim()];
    i += 1;
    while (i < lines.length && !isBlockStarter(lines, i)) {
      paraLines.push(lines[i].trim());
      i += 1;
    }
    blocks.push(
      <p key={`${keyPrefix}-p-${i}`}>
        {paraLines.map((pl, pi) => (
          <Fragment key={pi}>
            {pi > 0 && <br />}
            {renderInlineMarkdown(pl, `${keyPrefix}-p-${i}-${pi}`)}
          </Fragment>
        ))}
      </p>
    );
  }

  return blocks;
}

export function CoachMarkdown({ content, className }: CoachMarkdownProps) {
  const rendered = useMemo(() => parseMarkdownBlocks(content || ""), [content]);
  return (
    <div className={className ? `coach-md ${className}` : "coach-md"}>
      {rendered}
    </div>
  );
}
