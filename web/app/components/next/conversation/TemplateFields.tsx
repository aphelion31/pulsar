// Approved-template picker with inputs for every value the template needs.
import { useEffect, useState } from "react";
import { acct, api } from "~/lib/api";
import { t } from "~/lib/i18n";
import {
  buildTemplateMessage,
  emptyTemplateValues,
  templateFields,
  templatePreview,
  type TemplateValues,
  type WhatsAppTemplateItem,
} from "~/lib/whatsappTemplate";

export type TemplateMessage = NonNullable<ReturnType<typeof buildTemplateMessage>>;

export const fieldClass =
  "mt-1 w-full rounded-lg border border-n-weak bg-n-solid-1 px-2.5 py-1.5 text-sm text-n-slate-12 focus-visible:outline-2 focus-visible:outline-n-brand";

/** `onChange` gets the message to send, or null while the template is incomplete. Key it by inbox. */
export function TemplateFields({
  accountId,
  inboxId,
  onChange,
}: {
  accountId: number;
  inboxId: number;
  onChange: (message: TemplateMessage | null) => void;
}) {
  const [templates, setTemplates] = useState<WhatsAppTemplateItem[] | null>(null);
  const [selected, setSelected] = useState("");
  const [values, setValues] = useState<TemplateValues>(emptyTemplateValues);
  const [error, setError] = useState("");

  useEffect(() => {
    let live = true;
    api<{ payload?: WhatsAppTemplateItem[] }>(`${acct(accountId)}/inboxes/${inboxId}/message_templates`)
      .then((res) => {
        if (live) setTemplates((res.payload ?? []).filter((x) => (x.status ?? "APPROVED").toUpperCase() === "APPROVED"));
      })
      .catch((e) => live && (setTemplates([]), setError(e instanceof Error ? e.message : String(e))));
    return () => {
      live = false;
    };
  }, [accountId, inboxId]);

  const id = (x: WhatsAppTemplateItem) => `${x.name}|${x.language}`;
  const tpl = templates?.find((x) => id(x) === selected);
  const fields = templateFields(tpl);

  function update(next: TemplateValues) {
    setValues(next);
    onChange(tpl ? buildTemplateMessage(tpl, next) : null);
  }

  const input = (key: string, label: string, value: string, set: (v: string) => void, extra?: { type?: string; maxLength?: number; optional?: boolean }) => (
    <label key={key} className="block text-xs text-n-slate-11">
      {label}
      <input
        type={extra?.type ?? "text"}
        maxLength={extra?.maxLength}
        required={!extra?.optional}
        value={value}
        onChange={(e) => set(e.target.value)}
        className={fieldClass}
      />
    </label>
  );

  if (templates === null) return <p role="status" className="text-xs text-n-slate-11">{t("PULSAR_WHATSAPP.TEMPLATE_LOADING")}</p>;
  return (
    <div className="space-y-3">
      {error && <p role="alert" className="text-xs text-n-ruby-11">{error}</p>}
      {templates.length === 0 ? (
        !error && <p className="text-xs text-n-slate-11">{t("PULSAR_WHATSAPP.TEMPLATE_NONE")}</p>
      ) : (
        <label className="block text-xs text-n-slate-11">
          {t("PULSAR_WHATSAPP.TEMPLATE_SELECT")}
          <select
            aria-label={t("PULSAR_WHATSAPP.TEMPLATE_SELECT")}
            value={selected}
            onChange={(e) => {
              setSelected(e.target.value);
              const next = emptyTemplateValues();
              setValues(next);
              const picked = templates.find((x) => id(x) === e.target.value);
              onChange(picked ? buildTemplateMessage(picked, next) : null);
            }}
            className={fieldClass}
          >
            <option value=""></option>
            {templates.map((x) => (
              <option key={id(x)} value={id(x)}>
                {x.name} ({x.language}){x.category ? `, ${x.category.toLowerCase()}` : ""}
              </option>
            ))}
          </select>
        </label>
      )}
      {fields.unsupported && <p role="alert" className="text-xs text-n-amber-11">{t("PULSAR_WHATSAPP.TEMPLATE_HEADER_UNSUPPORTED")}</p>}
      {fields.media &&
        input("media", t(`PULSAR_WHATSAPP.MEDIA_${fields.media}`), values.mediaUrl, (v) => update({ ...values, mediaUrl: v }), { type: "url" })}
      {fields.media === "DOCUMENT" &&
        input("name", t("PULSAR_WHATSAPP.DOCUMENT_NAME"), values.mediaName, (v) => update({ ...values, mediaName: v }), { optional: true })}
      {fields.headerKeys.map((k) =>
        input(`h${k}`, t("PULSAR_WHATSAPP.HEADER_VARIABLE", { n: k }), values.header[k] ?? "", (v) =>
          update({ ...values, header: { ...values.header, [k]: v } }),
        ),
      )}
      {fields.bodyKeys.map((k) =>
        input(`b${k}`, t("PULSAR_WHATSAPP.TEMPLATE_VARIABLE", { n: k }), values.body[k] ?? "", (v) =>
          update({ ...values, body: { ...values.body, [k]: v } }),
        ),
      )}
      {fields.buttons.map((b) =>
        input(
          `btn${b.index}`,
          t(b.type === "url" ? "PULSAR_WHATSAPP.BUTTON_URL" : "PULSAR_WHATSAPP.BUTTON_CODE", { text: b.text }),
          values.buttons[b.index] ?? "",
          (v) => update({ ...values, buttons: { ...values.buttons, [b.index]: v } }),
          // Meta caps offer codes at 15 characters.
          b.type === "copy_code" ? { maxLength: 15 } : undefined,
        ),
      )}
      {tpl && (
        <figure>
          <figcaption className="mb-1 text-xs text-n-slate-11">{t("PULSAR_WHATSAPP.TEMPLATE_PREVIEW")}</figcaption>
          <p className="whitespace-pre-wrap break-words rounded-lg bg-n-alpha-1 p-2.5 text-sm text-n-slate-12">{templatePreview(tpl, values)}</p>
        </figure>
      )}
    </div>
  );
}
