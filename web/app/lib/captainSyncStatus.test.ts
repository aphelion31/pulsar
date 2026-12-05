import { describe, expect, test } from "bun:test";
import { getCaptainSyncStatus, resolveCaptainSyncError } from "./captainSyncStatus";

describe("captainSyncStatus (#16956)", () => {
  test("maps known failure codes to translated messages", () => {
    expect(resolveCaptainSyncError("not_found")).toBe("Page not found");
    expect(resolveCaptainSyncError("access_denied")).toBe("Access denied");
    expect(resolveCaptainSyncError("timeout")).toBe("Page took too long to respond");
    expect(resolveCaptainSyncError("content_empty")).toBe("Page returned empty content");
    expect(resolveCaptainSyncError("fetch_failed")).toBe("Could not fetch page");
    expect(resolveCaptainSyncError("sync_error")).toBe("Unexpected error");
    expect(resolveCaptainSyncError("unknown_code")).toBe("Sync error");
    expect(resolveCaptainSyncError(null)).toBe("Sync error");
  });

  test("failed sync shows Failed to sync label and unwrapped reason in tooltip", () => {
    const res = getCaptainSyncStatus({
      status: "available",
      sync_status: "failed",
      error_code: "not_found",
    });

    expect(res.isFailed).toBe(true);
    expect(res.label).toBe("Failed to sync");
    expect(res.tooltip).toBe("Page not found");
  });

  test("falls back to metadata.error_code and default error label", () => {
    const withMeta = getCaptainSyncStatus({
      status: "available",
      sync_status: "failed",
      metadata: { error_code: "timeout" },
    });
    expect(withMeta.tooltip).toBe("Page took too long to respond");

    const withoutCode = getCaptainSyncStatus({
      status: "available",
      sync_status: "failed",
    });
    expect(withoutCode.tooltip).toBe("Sync error");
  });

  test("syncing and fallback statuses keep matching label and tooltip", () => {
    const syncing = getCaptainSyncStatus({
      status: "in_progress",
      sync_status: "syncing",
    });
    expect(syncing.isFailed).toBe(false);
    expect(syncing.label).toBe("updating...");
    expect(syncing.tooltip).toBe("updating...");
  });
});
