// WhatsApp-first composer helpers: the 24-hour reply window, approved template sending,
// reply options (sent as WhatsApp buttons or a list) and the typing indicator.
import { Clock, ListChecks, Plus, Send, X } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { api, type Conversation, type Message } from "~/lib/api";
import { t } from "~/lib/i18n";
import { Dialog } from "../Dialog";
import { TemplateFields, type TemplateMessage } from "./TemplateFields";

/** Meta hides the indicator after 25 seconds, so it is refreshed a little before that. */
const TYPING_REFRESH_MS = 20_000;
/** Below this the banner turns into a warning. */
const WINDOW_WARNING_MS = 2 * 60 * 60 * 1000;
/** WhatsApp limits: 3 reply buttons, otherwise a list of up to 10 rows. */
export const MAX_BUTTONS = 3;
export const MAX_OPTIONS = 10;

export type ReplyWindow = {
  /** The channel limits free-form replies to 24 hours after the customer's last message. */
  windowed: boolean;
  open: boolean;
  remainingMs: number;
};

function useNow(intervalMs: number) {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const id = setInterval(() => setNow(Date.now()), intervalMs);
    return () => clearInterval(id);
  }, [intervalMs]);
  return now;
}

/** Live view of the conversation's reply window; ticks every 30 seconds so it closes on time. */
export function useReplyWindow(conversation?: Conversation): ReplyWindow {
  const now = useNow(30_000);
  const endsAt = conversation?.messaging_window_ends_at ?? null;
  const canReply = conversation?.can_reply ?? true;
  const windowed = endsAt != null || canReply === false;
  if (!windowed) return { windowed: false, open: true, remainingMs: Infinity };
  const remainingMs = endsAt != null ? endsAt * 1000 - now : 0;
  return { windowed: true, open: remainingMs > 0, remainingMs: Math.max(remainingMs, 0) };
}

function formatRemaining(ms: number) {
  const totalMin = Math.max(1, Math.ceil(ms / 60_000));
  const h = Math.floor(totalMin / 60);
  const m = totalMin % 60;
  return h > 0 ? t("PULSAR_WHATSAPP.HOURS_MINUTES", { h, m }) : t("PULSAR_WHATSAPP.MINUTES", { m });
}

export function ReplyWindowBanner({
  win,
  neverWrote,
  onSendTemplate,
}: {
  win: ReplyWindow;
  neverWrote: boolean;
  onSendTemplate?: () => void;
}) {
  if (!win.windowed) return null;
  if (win.open) {
    const warn = win.remainingMs < WINDOW_WARNING_MS;
    return (
      <div
        className={`flex items-center gap-1.5 px-3 pt-2 text-[11px] ${warn ? "text-n-amber-11" : "text-n-slate-10"}`}
        role="status"
      >
        <Clock className="size-3" />
        {t(warn ? "PULSAR_WHATSAPP.WINDOW_CLOSING" : "PULSAR_WHATSAPP.WINDOW_OPEN", {
          time: formatRemaining(win.remainingMs),
        })}
      </div>
    );
  }
  return (
    <div className="mx-3 mt-2 flex flex-wrap items-center justify-between gap-2 rounded-lg border border-n-amber-6/50 bg-n-amber-2 px-3 py-2 text-xs text-n-amber-12" role="alert">
      <span className="flex items-center gap-1.5">
        <Clock className="size-3.5 shrink-0" />
        {t(neverWrote ? "PULSAR_WHATSAPP.WINDOW_NEVER" : "PULSAR_WHATSAPP.WINDOW_CLOSED")}
      </span>
      {onSendTemplate && (
        <button
          type="button"
          onClick={onSendTemplate}
          className="rounded-md bg-n-brand px-2.5 py-1 text-xs font-medium text-white hover:bg-n-blue-10"
        >
          {t("PULSAR_WHATSAPP.SEND_TEMPLATE")}
        </button>
      )}
    </div>
  );
}

/** Picks an approved template, fills its variables and sends it as a message. */
export function TemplateSender({
  accountId,
  inboxId,
  base,
  onSent,
  onClose,
}: {
  accountId: number;
  inboxId: number;
  base: string;
  onSent: (m: Message) => void;
  onClose: () => void;
}) {
  const [message, setMessage] = useState<TemplateMessage | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");

  async function send(e: React.FormEvent) {
    e.preventDefault();
    if (!message || busy) return;
    setBusy(true);
    setError("");
    try {
      onSent(await api<Message>(`${base}/messages`, { method: "POST", json: { ...message, echo_id: crypto.randomUUID() } }));
      onClose();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
      setBusy(false);
    }
  }

  return (
    <Dialog title={t("PULSAR_WHATSAPP.TEMPLATE_TITLE")} onClose={onClose}>
      <form onSubmit={send}>
        <TemplateFields accountId={accountId} inboxId={inboxId} onChange={setMessage} />
        {error && <p role="alert" className="mt-2 text-xs text-n-ruby-11">{error}</p>}
        <div className="mt-4 flex justify-end gap-2">
          <button type="button" onClick={onClose} className="rounded-lg px-3 py-1.5 text-xs text-n-slate-11 hover:bg-n-alpha-2 focus-visible:outline-2 focus-visible:outline-n-brand">
            {t("PULSAR_WHATSAPP.CANCEL")}
          </button>
          <button
            type="submit"
            disabled={busy || !message}
            className="inline-flex items-center gap-1.5 rounded-lg bg-n-brand px-3 py-1.5 text-xs font-medium text-white hover:bg-n-blue-10 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-n-brand disabled:opacity-40"
          >
            <Send className="size-3.5" />
            {t("PULSAR_WHATSAPP.SEND")}
          </button>
        </div>
      </form>
    </Dialog>
  );
}

/** Editor for the options that go out as WhatsApp reply buttons (up to 3) or a list (up to 10). */
export function ReplyOptionsEditor({
  options,
  listLabel,
  onChange,
  onListLabelChange,
  onRemove,
}: {
  options: string[];
  listLabel: string;
  onChange: (options: string[]) => void;
  onListLabelChange: (label: string) => void;
  onRemove: () => void;
}) {
  const asList = options.length > MAX_BUTTONS;
  return (
    <div className="mb-2 rounded-lg border border-n-weak bg-n-solid-2 p-2.5">
      <div className="mb-1.5 flex items-center justify-between">
        <span className="flex items-center gap-1.5 text-xs font-medium text-n-slate-12">
          <ListChecks className="size-3.5" />
          {t("PULSAR_WHATSAPP.OPTIONS_TITLE")}
        </span>
        <button type="button" onClick={onRemove} aria-label={t("PULSAR_WHATSAPP.CANCEL")} className="text-n-slate-10 hover:text-n-slate-12">
          <X className="size-3.5" />
        </button>
      </div>
      <p className="mb-2 text-[11px] text-n-slate-10">{t("PULSAR_WHATSAPP.OPTIONS_HINT")}</p>
      <div className="grid gap-1.5 sm:grid-cols-2">
        {options.map((o, i) => (
          <div key={i} className="flex items-center gap-1">
            <input
              value={o}
              maxLength={asList ? 24 : 20}
              placeholder={t("PULSAR_WHATSAPP.OPTIONS_PLACEHOLDER", { n: i + 1 })}
              onChange={(e) => onChange(options.map((x, j) => (j === i ? e.target.value : x)))}
              className="w-full rounded-md border border-n-weak bg-n-solid-1 px-2 py-1 text-xs text-n-slate-12"
            />
            {options.length > 1 && (
              <button
                type="button"
                aria-label={t("PULSAR_WHATSAPP.CANCEL")}
                onClick={() => onChange(options.filter((_, j) => j !== i))}
                className="text-n-slate-10 hover:text-n-slate-12"
              >
                <X className="size-3" />
              </button>
            )}
          </div>
        ))}
      </div>
      <div className="mt-2 flex flex-wrap items-center gap-2">
        {options.length < MAX_OPTIONS && (
          <button
            type="button"
            onClick={() => onChange([...options, ""])}
            className="inline-flex items-center gap-1 rounded-md px-2 py-1 text-xs text-n-blue-11 hover:bg-n-alpha-2"
          >
            <Plus className="size-3" />
            {t("PULSAR_WHATSAPP.OPTIONS_ADD_ROW")}
          </button>
        )}
        {asList && (
          <label className="flex items-center gap-1.5 text-xs text-n-slate-11">
            {t("PULSAR_WHATSAPP.OPTIONS_LIST_LABEL")}
            <input
              value={listLabel}
              maxLength={20}
              onChange={(e) => onListLabelChange(e.target.value)}
              className="w-32 rounded-md border border-n-weak bg-n-solid-1 px-2 py-1 text-xs text-n-slate-12"
            />
          </label>
        )}
      </div>
    </div>
  );
}

/** Throttled `toggle_typing_status`; WhatsApp shows it to the customer for about 25 seconds. */
export function useTypingIndicator(base: string) {
  const last = useRef(0);
  useEffect(() => {
    last.current = 0;
  }, [base]);
  return useMemo(
    () => ({
      ping() {
        const now = Date.now();
        if (now - last.current < TYPING_REFRESH_MS) return;
        last.current = now;
        api(`${base}/toggle_typing_status`, { method: "POST", json: { typing_status: "on" } }).catch(() => {});
      },
      stop() {
        if (!last.current) return;
        last.current = 0;
        api(`${base}/toggle_typing_status`, { method: "POST", json: { typing_status: "off" } }).catch(() => {});
      },
    }),
    [base],
  );
}

export const QUICK_REACTIONS = ["👍", "❤️", "😂", "😮", "😢", "🙏"];
