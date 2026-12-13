import { useEffect, useState } from "react";
import Button from "~/components/next/Button";
import Spinner from "~/components/next/Spinner";
import TextArea from "~/components/next/TextArea";
import { acct, api } from "~/lib/api";
import { t } from "~/lib/i18n";
import type { ContactItem } from "./types";

type ContactableInbox = {
  source_id: string;
  inbox: { id: number; name: string; channel_type: string };
};

type Props = {
  accountId: number;
  contact: ContactItem;
  open: boolean;
  onClose: () => void;
  onCreated: (conversationId: number) => void;
};

/** Starts an outgoing conversation with a contact (POST /conversations with an initial message). */
export default function NewConversationDialog({ accountId, contact, open, onClose, onCreated }: Props) {
  const [inboxes, setInboxes] = useState<ContactableInbox[]>([]);
  const [loading, setLoading] = useState(false);
  const [inboxId, setInboxId] = useState<number | null>(null);
  const [message, setMessage] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");

  useEffect(() => {
    if (!open) return;
    let active = true;
    setLoading(true);
    setError("");
    setMessage("");
    api<{ payload: ContactableInbox[] }>(`${acct(accountId)}/contacts/${contact.id}/contactable_inboxes`)
      .then((r) => {
        if (!active) return;
        const list = r.payload ?? [];
        setInboxes(list);
        setInboxId(list[0]?.inbox.id ?? null);
      })
      .catch((e: unknown) => {
        if (active) setError(e instanceof Error ? e.message : t("NEW_CONVERSATION.FORM.ERROR_MESSAGE"));
      })
      .finally(() => {
        if (active) setLoading(false);
      });
    return () => {
      active = false;
    };
  }, [open, accountId, contact.id]);

  if (!open) return null;

  const selected = inboxes.find((i) => i.inbox.id === inboxId);
  const canSend = !!selected && message.trim().length > 0 && !busy;

  async function submit(e: React.FormEvent) {
    e.preventDefault();
    if (!selected || !message.trim()) return;
    setBusy(true);
    setError("");
    try {
      const conv = await api<{ id: number }>(`${acct(accountId)}/conversations`, {
        method: "POST",
        json: {
          inbox_id: selected.inbox.id,
          contact_id: contact.id,
          source_id: selected.source_id,
          message: { content: message.trim() },
        },
      });
      onCreated(conv.id);
    } catch (err) {
      setError(err instanceof Error ? err.message : t("NEW_CONVERSATION.FORM.ERROR_MESSAGE"));
    } finally {
      setBusy(false);
    }
  }

  return (
    <div
      role="dialog"
      aria-modal="true"
      aria-labelledby="new-conversation-title"
      className="fixed inset-0 z-50 flex items-center justify-center p-4 bg-black/40 backdrop-blur-xs animate-in fade-in duration-200"
      onMouseDown={(e) => {
        if (e.target === e.currentTarget && !busy) onClose();
      }}
    >
      <form
        onSubmit={submit}
        className="relative w-full max-w-lg max-h-[90vh] overflow-y-auto rounded-2xl border border-n-weak bg-n-surface-1 p-6 shadow-2xl flex flex-col gap-5"
      >
        <div className="flex flex-col gap-1 border-b border-n-weak pb-3">
          <h3 id="new-conversation-title" className="text-base font-medium text-n-slate-12">
            {t("NEW_CONVERSATION.TITLE")}
          </h3>
          <p className="text-xs text-n-slate-11">{t("NEW_CONVERSATION.DESC")}</p>
        </div>

        {error && (
          <div role="alert" className="rounded-lg bg-n-ruby-9/10 border border-n-ruby-8/30 p-3 text-xs text-n-ruby-11">
            {error}
          </div>
        )}

        <div className="text-sm text-n-slate-11">
          {t("NEW_CONVERSATION.FORM.TO.LABEL")}:{" "}
          <span className="font-medium text-n-slate-12">{contact.name || contact.email || contact.phone_number}</span>
        </div>

        {loading ? (
          <div className="flex justify-center py-4">
            <Spinner />
          </div>
        ) : inboxes.length === 0 ? (
          <p className="text-sm text-n-slate-11">{t("NEW_CONVERSATION.NO_INBOX")}</p>
        ) : (
          <>
            <label className="grid gap-1 text-sm text-n-slate-12">
              {t("NEW_CONVERSATION.FORM.INBOX.LABEL")}
              <select
                value={inboxId ?? ""}
                onChange={(e) => setInboxId(Number(e.target.value))}
                className="rounded-lg border border-n-weak bg-n-background px-3 py-2 text-sm"
              >
                {inboxes.map((i) => (
                  <option key={i.inbox.id} value={i.inbox.id}>
                    {i.inbox.name}
                  </option>
                ))}
              </select>
            </label>
            <div className="grid gap-1 text-sm text-n-slate-12">
              <span>{t("NEW_CONVERSATION.FORM.MESSAGE.LABEL")}</span>
              <TextArea
                modelValue={message}
                onModelValueChange={setMessage}
                placeholder={t("NEW_CONVERSATION.FORM.MESSAGE.PLACEHOLDER")}
                autofocus
                autoHeight
                minHeight="6rem"
              />
            </div>
          </>
        )}

        <div className="flex justify-end gap-2">
          <Button type="button" variant="faded" color="slate" label={t("NEW_CONVERSATION.FORM.CANCEL")} onClick={onClose} disabled={busy} />
          <Button type="submit" label={t("NEW_CONVERSATION.FORM.SUBMIT")} disabled={!canSend} isLoading={busy} />
        </div>
      </form>
    </div>
  );
}
