import type { Conversation } from "~/lib/api";
import { isSafeHttpLink } from "~/lib/format";

const WWW_PREFIX = /^www\./i;
const HAS_SCHEME = /^https?:\/\//i;
const WEB_ADDRESS_HOST = /\.[a-z]{2,}$/i;

export function isUnverifiedWebWidgetSession(
  conversation: { meta?: { channel?: string; hmac_verified?: boolean }; channel?: string } | null | undefined,
  channelType?: string,
): boolean {
  if (!conversation) return false;
  const ch = channelType || conversation.channel || conversation.meta?.channel || "";
  if (ch !== "Channel::WebWidget") return false;
  return !conversation.meta?.hmac_verified;
}

export function getHostNameFromURL(url: string): string | null {
  try {
    return new URL(url).hostname || null;
  } catch {
    return null;
  }
}

export function isExternalLink(
  url: string,
  currentHost = typeof window !== "undefined" ? window.location.host : "",
): boolean {
  if (!isSafeHttpLink(url)) return false;
  try {
    return new URL(url).host !== currentHost;
  } catch {
    return false;
  }
}

function getHostNameFromLinkText(text: string): string | null {
  const trimmed = text.trim();
  if (!trimmed || /\s/.test(trimmed)) return null;
  const hostName = getHostNameFromURL(HAS_SCHEME.test(trimmed) ? trimmed : `https://${trimmed}`);
  return hostName && WEB_ADDRESS_HOST.test(hostName) ? hostName : null;
}

export function getMisleadingLinkTextHost(text: string, url: string): string | null {
  const shownHost = getHostNameFromLinkText(text);
  const targetHost = getHostNameFromURL(url);
  if (!shownHost || !targetHost) return null;
  const isSameSite = shownHost.replace(WWW_PREFIX, "") === targetHost.replace(WWW_PREFIX, "");
  return isSameSite ? null : shownHost;
}

export function splitUrlForDisplay(url: string): { scheme: string; host: string; rest: string } {
  try {
    const u = new URL(url);
    return {
      scheme: `${u.protocol}//`,
      host: u.host,
      rest: `${u.pathname}${u.search}${u.hash}`,
    };
  } catch {
    return { scheme: "", host: url, rest: "" };
  }
}

export function shouldPromptForUnverifiedLink(opts: {
  isUnverified: boolean;
  url: string;
  text: string;
  trustedHosts?: string[];
  currentHost?: string;
}): boolean {
  if (!opts.isUnverified) return false;
  if (!isExternalLink(opts.url, opts.currentHost)) return false;
  const host = getHostNameFromURL(opts.url);
  if (!host) return false;
  const isMisleading = Boolean(getMisleadingLinkTextHost(opts.text, opts.url));
  if ((opts.trustedHosts ?? []).includes(host) && !isMisleading) return false;
  return true;
}

function esc(raw: string): string {
  return raw
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;")
    .replaceAll("'", "&#39;");
}

/** Escapes message text and renders Markdown or bare http(s) links as safe clickable anchors. */
export function renderMessageHtml(raw: string): string {
  const anchors: string[] = [];
  let s = raw.replace(/\[([^\]]+)\]\((https?:\/\/[^\s)]+)\)/gi, (_m, label: string, url: string) => {
    const idx = anchors.length;
    anchors.push(
      `<a href="${esc(url)}" target="_blank" rel="noopener noreferrer" class="underline break-all">${esc(label)}</a>`,
    );
    return `\u0000LNK${idx}\u0000`;
  });

  s = s.replace(/\bhttps?:\/\/[^\s<>"')]+/gi, (url) => {
    const idx = anchors.length;
    anchors.push(
      `<a href="${esc(url)}" target="_blank" rel="noopener noreferrer" class="underline break-all">${esc(url)}</a>`,
    );
    return `\u0000LNK${idx}\u0000`;
  });

  return esc(s)
    .replaceAll("\n", "<br />")
    .replace(/\u0000LNK(\d+)\u0000/g, (_m, i: string) => anchors[Number(i)] ?? "");
}
