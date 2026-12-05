import { t } from "~/lib/i18n";

const ERROR_CODE_KEYS: Record<string, string> = {
  not_found: "CAPTAIN.DOCUMENTS.SYNC_ERRORS.NOT_FOUND",
  access_denied: "CAPTAIN.DOCUMENTS.SYNC_ERRORS.ACCESS_DENIED",
  timeout: "CAPTAIN.DOCUMENTS.SYNC_ERRORS.TIMEOUT",
  content_empty: "CAPTAIN.DOCUMENTS.SYNC_ERRORS.CONTENT_EMPTY",
  fetch_failed: "CAPTAIN.DOCUMENTS.SYNC_ERRORS.FETCH_FAILED",
  sync_error: "CAPTAIN.DOCUMENTS.SYNC_ERRORS.SYNC_ERROR",
};

export type SyncStatusDoc = {
  status: string;
  sync_status: string | null;
  error_code?: string | null;
  metadata?: { error_code?: string | null } | null;
  last_synced_at?: number | null;
};

export function resolveCaptainSyncError(errorCode?: string | null): string {
  const key = errorCode ? ERROR_CODE_KEYS[errorCode] : undefined;
  return t(key ?? "CAPTAIN.DOCUMENTS.SYNC_ERRORS.DEFAULT");
}

export function getCaptainSyncStatus(doc: SyncStatusDoc): {
  label: string;
  tooltip: string;
  isFailed: boolean;
} {
  if (doc.sync_status === "failed") {
    const errorCode = doc.error_code ?? doc.metadata?.error_code;
    return {
      label: t("CAPTAIN.DOCUMENTS.SYNC_STATUS.FAILED"),
      // Failed sync tooltips show the failure reason directly because the label already says "Failed to sync".
      tooltip: resolveCaptainSyncError(errorCode),
      isFailed: true,
    };
  }

  if (doc.sync_status === "syncing") {
    const label = t("CAPTAIN.DOCUMENTS.SYNC_STATUS.SYNCING");
    return { label, tooltip: label, isFailed: false };
  }

  if (doc.sync_status === "synced") {
    const label = doc.last_synced_at
      ? t("CAPTAIN.DOCUMENTS.SYNC_STATUS.SYNCED", {
          time: new Date(doc.last_synced_at * 1000).toLocaleDateString(),
        })
      : "synced";
    return { label, tooltip: label, isFailed: false };
  }

  const label = doc.sync_status || doc.status;
  return { label, tooltip: label, isFailed: false };
}
