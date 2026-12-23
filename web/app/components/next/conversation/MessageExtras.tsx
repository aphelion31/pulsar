// Bubble content that is not text or a file: shared location and contact, unsupported and failed messages.
import { MapPin, RotateCcw, UserRound } from "lucide-react";
import { useState, type ReactNode } from "react";
import { useNavigate } from "react-router";
import { acct, api, type Attachment, type Contact, type Message } from "~/lib/api";
import { t } from "~/lib/i18n";

const linkClass = "text-xs font-medium underline underline-offset-2 hover:no-underline focus-visible:outline-2 focus-visible:outline-current";

function Card({ icon, label, children }: { icon: ReactNode; label: string; children: ReactNode }) {
  return (
    <div className="mt-2 flex items-start gap-2 text-sm">
      <span className="mt-0.5 shrink-0" aria-hidden>{icon}</span>
      <div className="min-w-0 break-words">
        <div className="text-xs opacity-75">{label}</div>
        {children}
      </div>
    </div>
  );
}

export function LocationAttachment({ a, sender }: { a: Attachment; sender: string }) {
  return (
    <Card icon={<MapPin className="size-4" />} label={t("CONVERSATION.SHARED_ATTACHMENT.LOCATION", { sender })}>
      {a.fallback_title && <div>{a.fallback_title}</div>}
      <a href={`https://maps.google.com/?q=${a.coordinates_lat},${a.coordinates_long}`} target="_blank" rel="noreferrer" className={linkClass}>
        {t("COMPONENTS.LOCATION_BUBBLE.SEE_ON_MAP")}
      </a>
    </Card>
  );
}

export function ContactAttachment({ a, sender, accountId }: { a: Attachment; sender: string; accountId: number }) {
  const navigate = useNavigate();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const phone = a.fallback_title ?? "";
  const digits = phone.replace(/\D/g, "");
  const meta = a.meta ?? {};
  const name = `${meta.first_name ?? meta.firstName ?? ""} ${meta.last_name ?? meta.lastName ?? ""}`.trim();

  /** Opens the contact with this number, creating it first when there is none. */
  async function save() {
    setBusy(true);
    setError("");
    try {
      const found = await api<{ payload: Contact[] }>(`${acct(accountId)}/contacts/search?q=${digits}`);
      let id = found.payload.find((c) => c.phone_number?.replace(/\D/g, "") === digits)?.id;
      if (!id) {
        const res = await api<{ payload: { contact: Contact } }>(`${acct(accountId)}/contacts`, {
          method: "POST",
          json: { name: name || phone, phone_number: `+${digits}` },
        });
        id = res.payload.contact.id;
      }
      navigate(`/accounts/${accountId}/contacts/${id}`);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      setBusy(false);
    }
  }

  return (
    <Card icon={<UserRound className="size-4" />} label={t("CONVERSATION.SHARED_ATTACHMENT.CONTACT", { sender })}>
      {name && <div className="font-medium">{name}</div>}
      <div>{phone}</div>
      {digits && !meta.is_contact_info_response && (
        <button type="button" onClick={() => void save()} disabled={busy} className={`${linkClass} disabled:opacity-50`}>
          {t("CONVERSATION.SAVE_CONTACT")}
        </button>
      )}
      {error && <p role="alert" className="text-xs">{error}</p>}
    </Card>
  );
}

export function UnsupportedContent({ channel }: { channel?: string }) {
  if (channel === "Channel::Whatsapp") {
    const [before, after = ""] = t("CONVERSATION.UNSUPPORTED_MESSAGE_WHATSAPP_DETAILS").split("{documentation}");
    return (
      <div className="space-y-1 text-sm">
        <p className="font-semibold">{t("CONVERSATION.UNSUPPORTED_MESSAGE_WHATSAPP_TITLE")}</p>
        <p>{t("CONVERSATION.UNSUPPORTED_MESSAGE_WHATSAPP")}</p>
        <p>
          {before}
          <a
            href="https://developers.facebook.com/documentation/business-messaging/whatsapp/embedded-signup/onboarding-business-app-users#linked-devices"
            target="_blank"
            rel="noopener noreferrer"
            className="underline underline-offset-2 hover:no-underline focus-visible:outline-2 focus-visible:outline-current"
          >
            {t("CONVERSATION.UNSUPPORTED_MESSAGE_WHATSAPP_LEARN_MORE")}
          </a>
          {after}
        </p>
      </div>
    );
  }
  const suffix = channel === "Channel::FacebookPage" ? "_FACEBOOK" : channel === "Channel::Instagram" ? "_INSTAGRAM" : channel === "Channel::Tiktok" ? "_TIKTOK" : "";
  return <p className="text-sm">{t(`CONVERSATION.UNSUPPORTED_MESSAGE${suffix}`)}</p>;
}

/** Provider error under a failed outgoing message. Chatwoot offers a retry for one day. */
export function MessageError({ m, onRetry }: { m: Message; onRetry: () => Promise<void> }) {
  const [busy, setBusy] = useState(false);
  const [retryError, setRetryError] = useState("");
  const error = m.content_attributes?.external_error ?? m.external_error;
  const canRetry = Date.now() / 1000 - m.created_at < 86_400 && (m.content != null || !!m.attachments?.length);
  return (
    <div role="status" className="mt-1 max-w-[min(36rem,85%)] text-right text-xs text-n-ruby-11">
      <p className="break-words">
        {t("CHAT_LIST.FAILED_TO_SEND")}
        {error ? `: ${error}` : ""}
      </p>
      {canRetry && (
        <button
          type="button"
          disabled={busy}
          onClick={() => {
            setBusy(true);
            setRetryError("");
            onRetry()
              .catch((e) => setRetryError(e instanceof Error ? e.message : String(e)))
              .finally(() => setBusy(false));
          }}
          className="inline-flex items-center gap-1 rounded-md px-1.5 py-0.5 font-medium underline underline-offset-2 hover:bg-n-ruby-3 focus-visible:outline-2 focus-visible:outline-n-ruby-9 disabled:opacity-50"
        >
          <RotateCcw className="size-3" aria-hidden />
          {t("PULSAR_WHATSAPP.RETRY")}
        </button>
      )}
      {retryError && <p role="alert">{retryError}</p>}
    </div>
  );
}
