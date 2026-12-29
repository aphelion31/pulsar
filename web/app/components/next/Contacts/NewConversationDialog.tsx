import { useEffect, useState } from "react";
import { useNavigate } from "react-router";
import { Dialog } from "~/components/next/Dialog";
import { fieldClass, TemplateFields, type TemplateMessage } from "~/components/next/conversation/TemplateFields";
import Button from "~/components/next/Button";
import { acct, api, type Contact, type Inbox } from "~/lib/api";
import { t } from "~/lib/i18n";

type Reachable = { source_id: string; inbox: Inbox };

/** Starts a conversation with a contact. WhatsApp only accepts an approved template as the first message. */
export default function NewConversationDialog({ accountId, contact, onClose }: { accountId: number; contact: Contact; onClose: () => void }) {
  const navigate = useNavigate();
  const [options, setOptions] = useState<Reachable[] | null>(null);
  const [inboxId, setInboxId] = useState(0);
  const [text, setText] = useState("");
  const [template, setTemplate] = useState<TemplateMessage | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");

  useEffect(() => {
    let live = true;
    Promise.all([
      api<{ payload: Reachable[] }>(`${acct(accountId)}/contacts/${contact.id}/contactable_inboxes`),
      // Agents only get the inboxes they belong to here, and the others reject the conversation.
      api<{ payload: Inbox[] }>(`${acct(accountId)}/inboxes`),
    ])
      .then(([reachable, mine]) => {
        if (!live) return;
        const list = reachable.payload.filter((r) => mine.payload.some((i) => i.id === r.inbox.id));
        setOptions(list);
        if (list.length === 1) setInboxId(list[0].inbox.id);
      })
      .catch((e) => live && (setOptions([]), setError(e instanceof Error ? e.message : String(e))));
    return () => {
      live = false;
    };
  }, [accountId, contact.id]);

  const chosen = options?.find((o) => o.inbox.id === inboxId);
  const whatsapp = chosen?.inbox.channel_type === "Channel::Whatsapp";
  const message = whatsapp ? template : text.trim() ? { content: text.trim() } : null;

  async function submit(e: React.FormEvent) {
    e.preventDefault();
    if (!chosen || !message || busy) return;
    setBusy(true);
    setError("");
    try {
      const created = await api<{ id: number }>(`${acct(accountId)}/conversations`, {
        method: "POST",
        json: { inbox_id: inboxId, contact_id: contact.id, source_id: chosen.source_id, message },
      });
      navigate(`/accounts/${accountId}/conversations/${created.id}`);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
      setBusy(false);
    }
  }

  return (
    <Dialog title={t("PULSAR_WHATSAPP.NEW_TITLE", { name: contact.name || contact.phone_number || contact.email || "" })} onClose={onClose}>
      <form onSubmit={submit} className="space-y-3">
        {options?.length === 0 && !error && <p className="text-xs text-n-slate-11">{t("PULSAR_WHATSAPP.NEW_NO_INBOX")}</p>}
        {!!options?.length && (
          <label className="block text-xs text-n-slate-11">
            {t("PULSAR_WHATSAPP.NEW_INBOX")}
            <select
              value={inboxId || ""}
              onChange={(e) => {
                setInboxId(Number(e.target.value));
                setTemplate(null);
              }}
              className={fieldClass}
            >
              <option value=""></option>
              {options.map((o) => (
                <option key={o.inbox.id} value={o.inbox.id}>
                  {o.inbox.name}
                </option>
              ))}
            </select>
          </label>
        )}
        {chosen &&
          (whatsapp ? (
            <TemplateFields key={inboxId} accountId={accountId} inboxId={inboxId} onChange={setTemplate} />
          ) : (
            <label className="block text-xs text-n-slate-11">
              {t("PULSAR_WHATSAPP.NEW_MESSAGE")}
              <textarea rows={4} required value={text} onChange={(e) => setText(e.target.value)} className={fieldClass} />
            </label>
          ))}
        {error && <p role="alert" className="text-xs text-n-ruby-11">{error}</p>}
        <div className="flex justify-end gap-2 pt-1">
          <Button type="button" sm slate faded label={t("PULSAR_WHATSAPP.CANCEL")} onClick={onClose} />
          <Button type="submit" sm disabled={busy || !message} label={t("PULSAR_WHATSAPP.SEND")} />
        </div>
      </form>
    </Dialog>
  );
}
