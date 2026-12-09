import { AlertTriangle, Check, Copy, X } from "lucide-react";
import { useEffect, useState } from "react";
import { t } from "~/lib/i18n";
import {
  getHostNameFromURL,
  getMisleadingLinkTextHost,
  splitUrlForDisplay,
} from "~/lib/unverifiedVisitor";

export type PendingUnverifiedLink = {
  url: string;
  text: string;
};

export function UnverifiedLinkPrompt({
  link,
  onClose,
  onTrustHost,
}: {
  link: PendingUnverifiedLink | null;
  onClose: () => void;
  onTrustHost: (host: string) => void;
}) {
  const [shouldTrustHost, setShouldTrustHost] = useState(false);
  const [copied, setCopied] = useState(false);

  useEffect(() => {
    setShouldTrustHost(false);
    setCopied(false);
  }, [link]);

  useEffect(() => {
    if (!link) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [link, onClose]);

  if (!link) return null;

  const destinationHost = getHostNameFromURL(link.url) ?? link.url;
  const misleadingTextHost = getMisleadingLinkTextHost(link.text, link.url);
  const urlParts = splitUrlForDisplay(link.url);

  const handleCopy = () => {
    navigator.clipboard?.writeText(link.url).catch(() => {});
    setCopied(true);
    setTimeout(() => setCopied(false), 1500);
  };

  const handleOpen = () => {
    if (shouldTrustHost && !misleadingTextHost && destinationHost) {
      onTrustHost(destinationHost);
    }
    window.open(link.url, "_blank", "noopener,noreferrer");
    onClose();
  };

  return (
    <div
      role="dialog"
      aria-modal="true"
      aria-label={t("CONVERSATION.UNVERIFIED_LINK.TITLE")}
      className="fixed inset-0 z-50 grid place-items-center bg-black/40 p-4"
    >
      <div className="w-full max-w-md rounded-2xl border border-n-weak bg-n-solid-1 p-5 shadow-2xl">
        <div className="flex items-start justify-between gap-3">
          <div>
            <h3 className="text-base font-semibold text-n-slate-12">
              {t("CONVERSATION.UNVERIFIED_LINK.TITLE")}
            </h3>
            <p className="mt-1 text-xs leading-relaxed text-n-slate-11">
              {t("CONVERSATION.UNVERIFIED_LINK.DESCRIPTION")}
            </p>
          </div>
          <button
            type="button"
            onClick={onClose}
            aria-label="Close"
            className="grid size-7 shrink-0 place-items-center rounded-lg text-n-slate-10 hover:bg-n-alpha-2 hover:text-n-slate-12"
          >
            <X className="size-4" />
          </button>
        </div>

        <div className="mt-4 space-y-3">
          {misleadingTextHost && (
            <p className="flex items-start gap-2 rounded-lg bg-n-amber-3 px-3 py-2 text-xs text-n-amber-11">
              <AlertTriangle className="mt-0.5 size-4 shrink-0" />
              <span className="min-w-0 break-words">
                {t("CONVERSATION.UNVERIFIED_LINK.TEXT_MISMATCH", {
                  shown: misleadingTextHost,
                  destination: destinationHost,
                })}
              </span>
            </p>
          )}

          <div className="flex items-start gap-2 rounded-lg bg-n-alpha-1 py-2 pl-3 pr-2">
            <p className="min-w-0 flex-1 max-h-24 overflow-y-auto break-all text-xs">
              <span className="text-n-slate-10">{urlParts.scheme}</span>
              <span className="font-semibold text-n-slate-12">{urlParts.host}</span>
              <span className="text-n-slate-10">{urlParts.rest}</span>
            </p>
            <button
              type="button"
              onClick={handleCopy}
              title={t("CONVERSATION.UNVERIFIED_LINK.COPY")}
              aria-label={t("CONVERSATION.UNVERIFIED_LINK.COPY")}
              className="grid size-7 shrink-0 place-items-center rounded-md text-n-slate-11 hover:bg-n-alpha-2 hover:text-n-slate-12"
            >
              {copied ? <Check className="size-3.5 text-n-teal-11" /> : <Copy className="size-3.5" />}
            </button>
          </div>

          {!misleadingTextHost && (
            <label className="flex cursor-pointer items-start gap-2 text-xs text-n-slate-11">
              <input
                type="checkbox"
                checked={shouldTrustHost}
                onChange={(e) => setShouldTrustHost(e.target.checked)}
                className="mt-0.5 rounded border-n-weak accent-n-brand"
              />
              <span className="min-w-0 break-words">
                {t("CONVERSATION.UNVERIFIED_LINK.DONT_ASK_AGAIN", {
                  domain: destinationHost,
                })}
              </span>
            </label>
          )}
        </div>

        <div className="mt-5 flex justify-end gap-2">
          <button
            type="button"
            onClick={onClose}
            className="h-8 rounded-lg border border-n-weak px-3 text-xs font-medium text-n-slate-12 hover:bg-n-alpha-2"
          >
            Cancel
          </button>
          <button
            type="button"
            onClick={handleOpen}
            className="h-8 rounded-lg bg-n-brand px-3.5 text-xs font-medium text-white hover:bg-n-blue-10"
          >
            {t("CONVERSATION.UNVERIFIED_LINK.CONFIRM", { domain: destinationHost })}
          </button>
        </div>
      </div>
    </div>
  );
}
