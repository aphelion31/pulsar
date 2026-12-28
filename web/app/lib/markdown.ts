import { parseImageSizeStyle } from "~/lib/format";

// Zero-dependency HTML-safe Markdown renderer & HTML-to-Markdown serializer for composer and Help Center articles.
function escapeHtml(raw: string): string {
  return raw
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;")
    .replaceAll("'", "&#39;");
}

function unescapeHtml(raw: string): string {
  return raw
    .replaceAll("&nbsp;", " ")
    .replaceAll("&#39;", "'")
    .replaceAll("&quot;", '"')
    .replaceAll("&gt;", ">")
    .replaceAll("&lt;", "<")
    .replaceAll("&amp;", "&");
}

function safeHref(rawUrl: string): string | null {
  const trimmed = rawUrl.trim();
  if (/^https?:\/\//i.test(trimmed) || trimmed.startsWith("/")) {
    return trimmed.replaceAll('"', "&quot;").replaceAll("'", "&#39;");
  }
  return null;
}

export type MarkdownRenderOptions = {
  followedHosts?: string[];
  allowTableCellLists?: boolean;
};

/** Single-pass literal HTML-escaped embed substitution so backslashes/placeholders inside captures never expand (#16979). */
export function substituteEmbedTemplate(template: string, captures: Record<string, string>): string {
  return template.replace(/%\{([a-zA-Z0-9_]+)\}/g, (full, key: string) =>
    Object.prototype.hasOwnProperty.call(captures, key) ? escapeHtml(captures[key]) : full,
  );
}

const TABLE_SEP_RE = /^\s*\|?(?:\s*:?-{3,}:?\s*\|)+\s*(?:\s*:?-{3,}:?\s*)?$/;
const ESCAPED_CELL_LIST_RE = /\\&lt;(\/?(?:ul|ol|li))&gt;/g;
const CELL_LIST_TAG_RE = /&lt;(\/?(?:ul|ol|li))&gt;/g;

function splitTableRow(line: string): string[] {
  let trimmed = line.trim();
  if (trimmed.startsWith("|")) trimmed = trimmed.slice(1);
  if (trimmed.endsWith("|")) trimmed = trimmed.slice(0, -1);
  return trimmed.split("|").map((c) => c.trim());
}

function formatTableCell(rawCell: string, opts?: MarkdownRenderOptions): string {
  const escaped = escapeHtml(rawCell);
  const inline = formatInline(escaped, opts);
  if (!opts?.allowTableCellLists) return inline;
  const preserved: string[] = [];
  const masked = inline.replace(ESCAPED_CELL_LIST_RE, (_m, tag: string) => {
    const idx = preserved.length;
    preserved.push(`&lt;${tag}&gt;`);
    return `\u0000ESC${idx}\u0000`;
  });
  const unescaped = masked.replace(CELL_LIST_TAG_RE, "<$1>");
  return unescaped.replace(/\u0000ESC(\d+)\u0000/g, (_m, i: string) => preserved[Number(i)] ?? "");
}

function isExternalUnfollowed(rawUrl: string, followedHosts?: string[]): boolean {
  if (!followedHosts || !/^https?:\/\//i.test(rawUrl.trim())) return false;
  try {
    const host = new URL(rawUrl.trim()).hostname.toLowerCase();
    return Boolean(host) && !followedHosts.some((h) => h.toLowerCase() === host);
  } catch {
    return true;
  }
}

function formatInline(escaped: string, opts?: MarkdownRenderOptions): string {
  // Inline code spans first so markers inside backticks stay literal.
  const codes: string[] = [];
  let s = escaped.replace(/`([^`]+)`/g, (_m, code: string) => {
    const idx = codes.length;
    codes.push(`<code class="rounded bg-n-alpha-2 px-1 py-0.5 font-mono text-[0.85em]">${code}</code>`);
    return `\u0000CODE${idx}\u0000`;
  });

  // Markdown images ![alt](url) before links — allow http(s)/relative URLs and bounded pixel sizing (#16907).
  s = s.replace(/!\[([^\]]*)\]\(([^)]+)\)/g, (_m, alt: string, url: string) => {
    const rawUrl = url.replaceAll("&amp;", "&");
    const href = safeHref(rawUrl);
    if (!href) return alt || url;
    const sizeStyle = parseImageSizeStyle(rawUrl);
    const styleAttr = sizeStyle ? ` style="${sizeStyle}"` : "";
    return `<img src="${href}" alt="${alt}"${styleAttr} class="my-1 max-w-full rounded" />`;
  });

  // Markdown links [text](url) — allow http(s) and relative paths only.
  s = s.replace(/\[([^\]]+)\]\(([^)]+)\)/g, (_m, label: string, url: string) => {
    const rawUrl = url.replaceAll("&amp;", "&");
    const href = safeHref(rawUrl);
    if (!href) return `${label} (${url})`;
    const rel = isExternalUnfollowed(rawUrl, opts?.followedHosts)
      ? "noopener noreferrer nofollow ugc"
      : "noopener noreferrer";
    return `<a href="${href}" target="_blank" rel="${rel}" class="text-n-brand underline">${label}</a>`;
  });

  s = s.replace(/~~([^~]+)~~/g, "<del>$1</del>");
  s = s.replace(/\*\*([^*]+)\*\*/g, "<strong>$1</strong>");
  s = s.replace(/(^|[\s(])_([^_]+)_/g, "$1<em>$2</em>");
  s = s.replace(/(^|[\s(])\*([^*\n]+)\*/g, "$1<em>$2</em>");

  return s.replace(/\u0000CODE(\d+)\u0000/g, (_m, i: string) => codes[Number(i)] ?? "");
}

export function renderSafeMarkdown(markdown: string, opts?: MarkdownRenderOptions): string {
  if (!markdown.trim()) return "";
  const lines = markdown.replace(/\r\n?/g, "\n").split("\n");
  const out: string[] = [];
  let codeLanguage: string | null = null;
  const codeLines: string[] = [];
  const closeCode = () => {
    const attr = codeLanguage ? ` class="language-${escapeHtml(codeLanguage)}"` : "";
    out.push(
      `<pre class="my-2 overflow-x-auto rounded-lg bg-n-alpha-2 p-3 font-mono text-xs"><code${attr}>${escapeHtml(codeLines.join("\n"))}</code></pre>`,
    );
    codeLines.length = 0;
    codeLanguage = null;
  };
  let listKind: "ul" | "ol" | null = null;

  const closeList = () => {
    if (listKind === "ul") {
      out.push("</ul>");
      listKind = null;
    } else if (listKind === "ol") {
      out.push("</ol>");
      listKind = null;
    }
  };

  for (let i = 0; i < lines.length; i += 1) {
    const line = lines[i];
    if (line.trimStart().startsWith("```")) {
      closeList();
      if (codeLanguage !== null) closeCode();
      else codeLanguage = line.trimStart().slice(3).trim().split(/\s+/, 1)[0];
      continue;
    }
    if (codeLanguage !== null) {
      codeLines.push(line);
      continue;
    }

    if (line.includes("|") && i + 1 < lines.length && TABLE_SEP_RE.test(lines[i + 1])) {
      closeList();
      const headers = splitTableRow(line);
      const bodyRows: string[][] = [];
      let j = i + 2;
      while (j < lines.length && lines[j].trim() && lines[j].includes("|")) {
        bodyRows.push(splitTableRow(lines[j]));
        j += 1;
      }
      const thHtml = headers
        .map((h) => `<th class="border-b border-n-weak px-3 py-2 text-left font-semibold">${formatTableCell(h, opts)}</th>`)
        .join("");
      const trHtml = bodyRows
        .map((row) => {
          const tds = headers
            .map((_, idx) => `<td class="border-b border-n-weak px-3 py-2 align-top [&_:is(ul,ol)]:my-0 [&_li]:my-0">${formatTableCell(row[idx] ?? "", opts)}</td>`)
            .join("");
          return `<tr>${tds}</tr>`;
        })
        .join("");
      out.push(
        `<table class="my-2 w-full border-collapse text-sm"><thead><tr>${thHtml}</tr></thead><tbody>${trHtml}</tbody></table>`,
      );
      i = j - 1;
      continue;
    }

    const escaped = escapeHtml(line);
    const trimmed = escaped.trim();
    if (!trimmed) {
      closeList();
      continue;
    }
    if (trimmed.startsWith("### ")) {
      closeList();
      out.push(`<h3 class="mt-3 mb-1 text-base font-semibold">${formatInline(trimmed.slice(4), opts)}</h3>`);
      continue;
    }
    if (trimmed.startsWith("## ")) {
      closeList();
      out.push(`<h2 class="mt-4 mb-1.5 text-lg font-semibold">${formatInline(trimmed.slice(3), opts)}</h2>`);
      continue;
    }
    if (trimmed.startsWith("# ")) {
      closeList();
      out.push(`<h1 class="mt-4 mb-2 text-xl font-semibold">${formatInline(trimmed.slice(2), opts)}</h1>`);
      continue;
    }
    if (trimmed.startsWith("- ") || trimmed.startsWith("* ")) {
      if (listKind !== "ul") {
        closeList();
        out.push('<ul class="my-1.5 list-disc space-y-1 pl-5">');
        listKind = "ul";
      }
      out.push(`<li>${formatInline(trimmed.slice(2), opts)}</li>`);
      continue;
    }
    const orderedMatch = /^\d+\.\s+(.+)$/.exec(trimmed);
    if (orderedMatch) {
      if (listKind !== "ol") {
        closeList();
        out.push('<ol class="my-1.5 list-decimal space-y-1 pl-5">');
        listKind = "ol";
      }
      out.push(`<li>${formatInline(orderedMatch[1], opts)}</li>`);
      continue;
    }
    closeList();
    if (trimmed.startsWith("&gt; ")) {
      out.push(
        `<blockquote class="my-2 border-l-2 border-n-weak pl-3 text-n-slate-11">${formatInline(trimmed.slice(5), opts)}</blockquote>`,
      );
      continue;
    }
    out.push(`<p class="my-1">${formatInline(escaped, opts)}</p>`);
  }

  closeList();
  if (codeLanguage !== null) closeCode();
  return out.join("\n");
}

function stripTags(raw: string): string {
  return unescapeHtml(raw.replace(/<br\s*\/?>/gi, "\n").replace(/<[^>]+>/g, ""));
}

/** Converts contentEditable HTML back into clean, XSS-safe Markdown without DOM runtime dependencies. */
export function htmlToMarkdown(html: string): string {
  if (!html.trim()) return "";
  let s = html.replace(/\r\n?/g, "\n");

  // Preserve fenced code blocks before processing inline code.
  const codeBlocks: string[] = [];
  s = s.replace(/<pre[^>]*>\s*<code[^>]*>([\s\S]*?)<\/code>\s*<\/pre>/gi, (_m, inner: string) => {
    const idx = codeBlocks.length;
    codeBlocks.push(`\n\`\`\`\n${stripTags(inner).trimEnd()}\n\`\`\`\n`);
    return `\u0000BLOCK${idx}\u0000`;
  });

  // Inline code spans.
  s = s.replace(/<code[^>]*>([\s\S]*?)<\/code>/gi, (_m, inner: string) => `\`${stripTags(inner)}\``);

  // Links — filter unsafe schemes cleanly.
  s = s.replace(/<a\b([^>]*)>([\s\S]*?)<\/a>/gi, (_m, attrs: string, inner: string) => {
    const hrefMatch = /\bhref\s*=\s*(?:"([^"]*)"|'([^']*)')/i.exec(attrs);
    const label = stripTags(inner).trim() || "link";
    const href = hrefMatch ? safeHref(unescapeHtml(hrefMatch[1] ?? hrefMatch[2] ?? "")) : null;
    return href ? `[${label}](${href})` : label;
  });

  // Inline emphasis & strikethrough.
  s = s.replace(/<(?:strong|b)\b[^>]*>([\s\S]*?)<\/(?:strong|b)>/gi, (_m, inner: string) => {
    const t = inner.trim();
    return t ? `**${t}**` : "";
  });
  s = s.replace(/<(?:em|i)\b[^>]*>([\s\S]*?)<\/(?:em|i)>/gi, (_m, inner: string) => {
    const t = inner.trim();
    return t ? `_${t}_` : "";
  });
  s = s.replace(/<(?:del|s|strike)\b[^>]*>([\s\S]*?)<\/(?:del|s|strike)>/gi, (_m, inner: string) => {
    const t = inner.trim();
    return t ? `~~${t}~~` : "";
  });

  // Ordered and unordered lists.
  s = s.replace(/<ol\b[^>]*>([\s\S]*?)<\/ol>/gi, (_m, body: string) => {
    let idx = 0;
    const items = body.replace(/<li\b[^>]*>([\s\S]*?)<\/li>/gi, (_im, li: string) => {
      idx += 1;
      return `${idx}. ${stripTags(li).trim()}\n`;
    });
    return `\n${items}\n`;
  });
  s = s.replace(/<ul\b[^>]*>([\s\S]*?)<\/ul>/gi, (_m, body: string) => {
    const items = body.replace(/<li\b[^>]*>([\s\S]*?)<\/li>/gi, (_im, li: string) => {
      return `- ${stripTags(li).trim()}\n`;
    });
    return `\n${items}\n`;
  });

  // Headings & blockquotes.
  s = s.replace(/<h1\b[^>]*>([\s\S]*?)<\/h1>/gi, (_m, inner: string) => `\n# ${stripTags(inner).trim()}\n`);
  s = s.replace(/<h2\b[^>]*>([\s\S]*?)<\/h2>/gi, (_m, inner: string) => `\n## ${stripTags(inner).trim()}\n`);
  s = s.replace(/<h3\b[^>]*>([\s\S]*?)<\/h3>/gi, (_m, inner: string) => `\n### ${stripTags(inner).trim()}\n`);
  s = s.replace(/<blockquote\b[^>]*>([\s\S]*?)<\/blockquote>/gi, (_m, inner: string) => {
    const lines = stripTags(inner)
      .trim()
      .split("\n")
      .map((l) => `> ${l.trim()}`);
    return `\n${lines.join("\n")}\n`;
  });

  // Paragraphs, divs, breaks, remaining tags.
  s = s.replace(/<br\s*\/?>/gi, "\n");
  s = s.replace(/<\/(?:p|div)>/gi, "\n");
  s = s.replace(/<(?:p|div)\b[^>]*>/gi, "");
  s = s.replace(/<[^>]+>/g, "");
  s = unescapeHtml(s);
  s = s.replace(/\u0000BLOCK(\d+)\u0000/g, (_m, i: string) => codeBlocks[Number(i)] ?? "");
  return s.replace(/\n{3,}/g, "\n\n").trim();
}
