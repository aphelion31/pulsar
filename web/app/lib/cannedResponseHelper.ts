import type { Canned, CannedFile } from "~/lib/api";

export const CANNED_VISIBILITY = {
  PERSONAL: "personal",
  SHARED: "shared",
} as const;

export function groupCannedResponses<
  T extends Pick<Canned, "short_code" | "visibility">,
>(items: T[], query: string): { items: T[]; defaultSelectedIndex: number } {
  const grouped = [
    ...items.filter((item) => item.visibility === CANNED_VISIBILITY.PERSONAL),
    ...items.filter((item) => item.visibility !== CANNED_VISIBILITY.PERSONAL),
  ];
  const term = query.trim().toLowerCase();
  const idx = term
    ? grouped.findIndex((item) => item.short_code.toLowerCase() === term)
    : -1;
  return {
    items: grouped,
    defaultSelectedIndex: idx >= 0 ? idx : 0,
  };
}

export type AttachmentChannel = {
  channelType: string;
  medium?: string;
  conversationType?: string;
  isInstagramChannel?: boolean;
  isOnPrivateNote?: boolean;
};

export type CannedPreviewFile = CannedFile & {
  isBlocked?: boolean;
};

const RICH_IMAGE_CHANNELS = new Set([
  "Channel::WebWidget",
  "Channel::Email",
  "Context::PrivateNote",
]);

const DEFAULT_MAX_FILE_BYTES = 40 * 1024 * 1024;
const CHANNEL_SIZE_LIMITS: Record<string, number> = {
  "Channel::Whatsapp": 16 * 1024 * 1024,
  "Channel::TwilioSms": 5 * 1024 * 1024,
  "Channel::Sms": 5 * 1024 * 1024,
  "Channel::Instagram": 8 * 1024 * 1024,
  "Channel::FacebookPage": 25 * 1024 * 1024,
  "Channel::Line": 10 * 1024 * 1024,
};

const INLINE_IMAGE_RE = /!\[[^\]]*\]\(([^)\s]+)[^)]*\)/g;
const BLOB_SIGNED_ID_RE = /\/rails\/active_storage\/blobs\/(?:redirect|proxy)\/([^/]+)\/([^?#\s)]*)/;

export function getChannelFormatting(channel: AttachmentChannel | null): {
  isRichChannel: boolean;
} {
  if (!channel) return { isRichChannel: false };
  if (channel.isOnPrivateNote) return { isRichChannel: true };
  return { isRichChannel: RICH_IMAGE_CHANNELS.has(channel.channelType) };
}

export function uniqueBySignedId<T extends { signed_id: string }>(files: T[]): T[] {
  const seen = new Set<string>();
  const out: T[] = [];
  for (const f of files) {
    if (!f.signed_id || seen.has(f.signed_id)) continue;
    seen.add(f.signed_id);
    out.push(f);
  }
  return out;
}

export function canSendFile(
  file: Pick<CannedFile, "signed_id" | "content_type" | "byte_size">,
  channel: AttachmentChannel | null,
): boolean {
  if (!channel || !file.signed_id) return false;
  if (channel.isOnPrivateNote || RICH_IMAGE_CHANNELS.has(channel.channelType)) {
    return file.byte_size == null || file.byte_size <= DEFAULT_MAX_FILE_BYTES;
  }
  const ct = (file.content_type || "").toLowerCase();
  const limit = CHANNEL_SIZE_LIMITS[channel.channelType] ?? DEFAULT_MAX_FILE_BYTES;
  if (file.byte_size != null && file.byte_size > limit) return false;

  if (channel.channelType === "Channel::Sms") {
    return false;
  }
  if (channel.channelType === "Channel::TwilioSms" && channel.medium !== "whatsapp") {
    return ct.startsWith("image/") || ct === "application/pdf";
  }
  if (channel.channelType === "Channel::Instagram" || channel.isInstagramChannel) {
    return ct.startsWith("image/") || ct.startsWith("video/") || ct.startsWith("audio/");
  }
  if (channel.channelType === "Channel::Tiktok") {
    return ct.startsWith("image/") || ct.startsWith("video/");
  }
  return true;
}

function extractInlineBlobImages(content: string): CannedFile[] {
  const images: CannedFile[] = [];
  for (const match of content.matchAll(INLINE_IMAGE_RE)) {
    const rawUrl = match[1] ?? "";
    const blobMatch = BLOB_SIGNED_ID_RE.exec(rawUrl);
    if (!blobMatch) continue;
    const signedId = decodeURIComponent(blobMatch[1]);
    const rawFilename = blobMatch[2] || "image.png";
    let filename = rawFilename;
    try {
      filename = decodeURIComponent(rawFilename);
    } catch {
      filename = rawFilename;
    }
    const ext = filename.split(".").pop()?.toLowerCase() || "png";
    const mimeExt = ext === "jpg" ? "jpeg" : ext;
    images.push({
      signed_id: signedId,
      filename,
      content_type: `image/${mimeExt}`,
      byte_size: 0,
      file_url: rawUrl,
    });
  }
  return uniqueBySignedId(images);
}

export function getCannedAttachments(
  response: Pick<Canned, "content" | "files">,
  channel: AttachmentChannel | null,
): {
  images: CannedFile[];
  sentImages: CannedFile[];
  sentFiles: CannedFile[];
  blockedFiles: CannedFile[];
  attachments: CannedFile[];
} {
  const { isRichChannel } = getChannelFormatting(channel);
  const files = response.files ?? [];
  const images = isRichChannel || !channel ? [] : extractInlineBlobImages(response.content || "");
  const sentImages = images.filter((f) => canSendFile(f, channel));
  const sentFiles = files.filter((f) => canSendFile(f, channel));
  const blockedFiles = channel ? files.filter((f) => !canSendFile(f, channel)) : [];
  const attachments = uniqueBySignedId([...sentImages, ...sentFiles]);
  return { images, sentImages, sentFiles, blockedFiles, attachments };
}

export function adaptCannedResponse(
  response: Pick<Canned, "content" | "files">,
  channel: AttachmentChannel | null,
): { content: string; attachments: CannedFile[] } {
  const { attachments } = getCannedAttachments(response, channel);
  return {
    content: response.content || "",
    attachments,
  };
}
