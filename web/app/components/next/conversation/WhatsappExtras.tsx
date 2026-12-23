// WhatsApp-first composer helpers: the 24-hour reply window, approved template sending,
// reply options (sent as WhatsApp buttons or a list) and the typing indicator.
import { Clock, ListChecks, Plus, Send, X } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { acct, api, type Conversation, type Message } from "~/lib/api";
import { t } from "~/lib/i18n";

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

type TemplateComponent = { type?: string; format?: string; text?: string };
type WhatsappTemplate = {
  name: string;
  language: string;
  status?: string;
  category?: string;
  components?: TemplateComponent[];
};

function placeholders(text?: string): string[] {
  const found = new Set<string>();
  for (const m of (text ?? "").matchAll(/\{\{\s*(\w+)\s*\}\}/g)) found.add(m[1]);
  return [...found];
}

function fill(text: string | undefined, values: Record<string, string>) {
  return (text ?? "").replace(/\{\{\s*(\w+)\s*\}\}/g, (match, key: string) => values[key] || match);
}

/** Picks an approved template, fills its text variables and sends it as a message. */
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
  const [templates, setTemplates] = useState<WhatsappTemplate[] | null>(null);
  const [selected, setSelected] = useState("");
  const [bodyValues, setBodyValues] = useState<Record<string, string>>({});
  const [headerValues, setHeaderValues] = useState<Record<string, string>>({});
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");

  useEffect(() => {
    let live = true;
    api<{ payload?: WhatsappTemplate[] }>(`${acct(accountId)}/inboxes/${inboxId}/message_templates`)
      .then((res) => {
        if (!live) return;
        const approved = (res.payload ?? []).filter((tpl) => (tpl.status ?? "APPROVED").toUpperCase() === "APPROVED");
        setTemplates(approved);
      })
      .catch((e) => live && (setTemplates([]), setError(e instanceof Error ? e.message : String(e))));
    return () => {
      live = false;
    };
  }, [accountId, inboxId]);

  const tpl = templates?.find((x) => `${x.name}|${x.language}` === selected);
  const header = tpl?.components?.find((c) => c.type?.toUpperCase() === "HEADER");
  const body = tpl?.components?.find((c) => c.type?.toUpperCase() === "BODY");
  const mediaHeader = header && header.format && header.format.toUpperCase() !== "TEXT";
  const headerKeys = mediaHeader ? [] : placeholders(header?.text);
  const bodyKeys = placeholders(body?.text);
  const missing = [...headerKeys.filter((k) => !headerValues[k]?.trim()), ...bodyKeys.filter((k) => !bodyValues[k]?.trim())];
  const preview = [mediaHeader ? "" : fill(header?.text, headerValues), fill(body?.text, bodyValues)]
    .filter(Boolean)
    .join("\n\n");

  async function send() {
    if (!tpl || missing.length || mediaHeader) return;
    setBusy(true);
    setError("");
    try {
      const processed: Record<string, Record<string, string>> = {};
      if (bodyKeys.length) processed.body = Object.fromEntries(bodyKeys.map((k) => [k, bodyValues[k].trim()]));
      if (headerKeys.length) processed.header = Object.fromEntries(headerKeys.map((k) => [k, headerValues[k].trim()]));
      const m = await api<Message>(`${base}/messages`, {
        method: "POST",
        json: {
          content: preview,
          echo_id: crypto.randomUUID(),
          template_params: { name: tpl.name, language: tpl.language, category: tpl.category, processed_params: processed },
        },
      });
      onSent(m);
      onClose();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  }

  const field = (key: string, values: Record<string, string>, set: (v: Record<string, string>) => void) => (
    <label key={key} className="block text-xs text-n-slate-11">
      {t("PULSAR_WHATSAPP.TEMPLATE_VARIABLE", { n: key })}
      <input
        value={values[key] ?? ""}
        onChange={(e) => set({ ...values, [key]: e.target.value })}
        className="mt-1 w-full rounded-lg border border-n-weak bg-n-solid-1 px-2.5 py-1.5 text-sm text-n-slate-12"
      />
    </label>
  );

  return (
    <div role="dialog" aria-modal="true" className="fixed inset-0 z-50 grid place-items-center bg-black/40 p-4" onClick={onClose}>
      <div className="w-full max-w-lg rounded-xl border border-n-weak bg-n-solid-1 p-4 shadow-xl" onClick={(e) => e.stopPropagation()}>
        <div className="mb-3 flex items-center justify-between">
          <h2 className="text-sm font-semibold text-n-slate-12">{t("PULSAR_WHATSAPP.TEMPLATE_TITLE")}</h2>
          <button type="button" onClick={onClose} aria-label={t("PULSAR_WHATSAPP.CANCEL")} className="text-n-slate-10 hover:text-n-slate-12">
            <X className="size-4" />
          </button>
        </div>
        {templates === null ? (
          <p className="text-xs text-n-slate-10">…</p>
        ) : templates.length === 0 ? (
          <p className="text-xs text-n-slate-11">{t("PULSAR_WHATSAPP.TEMPLATE_NONE")}</p>
        ) : (
          <div className="space-y-3">
            <select
              value={selected}
              onChange={(e) => {
                setSelected(e.target.value);
                setBodyValues({});
                setHeaderValues({});
              }}
              className="w-full rounded-lg border border-n-weak bg-n-solid-1 px-2.5 py-1.5 text-sm text-n-slate-12"
            >
              <option value="">{t("PULSAR_WHATSAPP.TEMPLATE_SELECT")}</option>
              {templates.map((x) => (
                <option key={`${x.name}|${x.language}`} value={`${x.name}|${x.language}`}>
                  {x.name} ({x.language}){x.category ? ` · ${x.category}` : ""}
                </option>
              ))}
            </select>
            {mediaHeader && <p className="text-xs text-n-amber-11">{t("PULSAR_WHATSAPP.TEMPLATE_MEDIA_UNSUPPORTED")}</p>}
            {headerKeys.map((k) => field(k, headerValues, setHeaderValues))}
            {bodyKeys.map((k) => field(k, bodyValues, setBodyValues))}
            {tpl && (
              <div>
                <div className="mb-1 text-[11px] font-medium uppercase tracking-wider text-n-slate-10">{t("PULSAR_WHATSAPP.TEMPLATE_PREVIEW")}</div>
                <p className="whitespace-pre-wrap rounded-lg bg-n-alpha-1 p-2.5 text-sm text-n-slate-12">{preview}</p>
              </div>
            )}
          </div>
        )}
        {error && <p role="alert" className="mt-2 text-xs text-n-ruby-11">{error}</p>}
        <div className="mt-4 flex justify-end gap-2">
          <button type="button" onClick={onClose} className="rounded-lg px-3 py-1.5 text-xs text-n-slate-11 hover:bg-n-alpha-2">
            {t("PULSAR_WHATSAPP.CANCEL")}
          </button>
          <button
            type="button"
            onClick={() => void send()}
            disabled={busy || !tpl || missing.length > 0 || !!mediaHeader}
            className="inline-flex items-center gap-1.5 rounded-lg bg-n-brand px-3 py-1.5 text-xs font-medium text-white hover:bg-n-blue-10 disabled:opacity-40"
          >
            <Send className="size-3.5" />
            {t("PULSAR_WHATSAPP.SEND")}
          </button>
        </div>
      </div>
    </div>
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
