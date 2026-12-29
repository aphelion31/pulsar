export type WhatsAppTemplateComponent = {
  type?: string;
  format?: string;
  text?: string;
  buttons?: { type?: string; text?: string; url?: string }[];
};

export type WhatsAppTemplateItem = {
  id?: string | number;
  name: string;
  status?: string;
  language?: string;
  namespace?: string;
  category?: string;
  components?: WhatsAppTemplateComponent[];
};

export type WhatsAppInboxOption = {
  id: number;
  name: string;
  channel_type?: string;
  message_templates?: WhatsAppTemplateItem[];
};

export type WhatsAppTemplateActionParam = {
  inbox_id: number;
  content: string;
  template_params: {
    name: string;
    namespace?: string;
    category?: string;
    language: string;
    processed_params: {
      body?: Record<string, string>;
      header?: Record<string, string>;
    };
  };
};

export function extractTemplateVariables(text?: string): string[] {
  if (!text) return [];
  const keys: string[] = [];
  const re = /\{\{([^}]+)\}\}/g;
  let m: RegExpExecArray | null;
  while ((m = re.exec(text)) !== null) {
    const key = m[1].trim();
    if (key && !keys.includes(key)) keys.push(key);
  }
  return keys;
}

export function getApprovedTemplates(inbox?: WhatsAppInboxOption | null): WhatsAppTemplateItem[] {
  const list = inbox?.message_templates;
  if (!Array.isArray(list)) return [];
  return list.filter((t) => String(t.status || "").toLowerCase() === "approved");
}

export function getTemplateHeaderMediaFormat(template?: WhatsAppTemplateItem | null): "IMAGE" | "VIDEO" | "DOCUMENT" | null {
  const header = template?.components?.find((c) => c.type === "HEADER");
  const fmt = String(header?.format || "").toUpperCase();
  if (fmt === "IMAGE" || fmt === "VIDEO" || fmt === "DOCUMENT") return fmt;
  return null;
}

export function getTemplateBodyVariables(template?: WhatsAppTemplateItem | null): string[] {
  const body = template?.components?.find((c) => c.type === "BODY");
  return extractTemplateVariables(body?.text);
}

export function getTemplateHeaderTextVariables(template?: WhatsAppTemplateItem | null): string[] {
  if (getTemplateHeaderMediaFormat(template)) return [];
  const header = template?.components?.find((c) => c.type === "HEADER");
  return extractTemplateVariables(header?.text);
}

export function isWhatsAppTemplateActionComplete(
  param: unknown,
  templates: WhatsAppTemplateItem[]
): boolean {
  if (!param || typeof param !== "object" || Array.isArray(param)) return false;
  const p = param as Partial<WhatsAppTemplateActionParam>;
  if (typeof p.inbox_id !== "number" || !Number.isInteger(p.inbox_id)) return false;
  if (typeof p.content !== "string" || !p.content.trim()) return false;
  const tp = p.template_params;
  if (!tp || typeof tp !== "object") return false;
  const approved = templates.find(
    (t) =>
      t.name === tp.name &&
      String(t.status || "").toLowerCase() === "approved" &&
      String(t.language || "").toLowerCase() === String(tp.language || "").toLowerCase()
  );
  if (!approved) return false;

  const processed = tp.processed_params || {};
  const bodyVars = getTemplateBodyVariables(approved);
  for (const k of bodyVars) {
    if (!String(processed.body?.[k] ?? "").trim()) return false;
  }
  const mediaFmt = getTemplateHeaderMediaFormat(approved);
  if (mediaFmt) {
    if (!String(processed.header?.media_url ?? "").trim()) return false;
    if (!String(processed.header?.media_type ?? "").trim()) return false;
  } else {
    for (const k of getTemplateHeaderTextVariables(approved)) {
      if (!String(processed.header?.[k] ?? "").trim()) return false;
    }
  }
  return true;
}

export function buildWhatsAppTemplateActionParam(
  inboxId: number,
  template: WhatsAppTemplateItem,
  bodyVars: Record<string, string>,
  headerVars: Record<string, string>,
  mediaUrl: string
): WhatsAppTemplateActionParam {
  const bodyComp = template.components?.find((c) => c.type === "BODY");
  let content = bodyComp?.text || template.name;
  for (const [k, v] of Object.entries(bodyVars)) {
    content = content.replaceAll(`{{${k}}}`, v);
  }
  const mediaFmt = getTemplateHeaderMediaFormat(template);
  const processed: WhatsAppTemplateActionParam["template_params"]["processed_params"] = {};
  if (Object.keys(bodyVars).length > 0) processed.body = { ...bodyVars };
  if (mediaFmt) {
    processed.header = { media_url: mediaUrl, media_type: mediaFmt.toLowerCase() };
  } else if (Object.keys(headerVars).length > 0) {
    processed.header = { ...headerVars };
  }
  return {
    inbox_id: inboxId,
    content,
    template_params: {
      name: template.name,
      namespace: template.namespace,
      category: template.category,
      language: template.language || "en",
      processed_params: processed,
    },
  };
}

export type WhatsAppButtonParam = { index: number; type: "url" | "copy_code"; text: string };

/** Buttons that need a value at send time: URL buttons with a variable and copy-code buttons. */
export function getTemplateButtonParams(template?: WhatsAppTemplateItem | null): WhatsAppButtonParam[] {
  const buttons = template?.components?.find((c) => c.type?.toUpperCase() === "BUTTONS")?.buttons ?? [];
  return buttons.flatMap((b, index): WhatsAppButtonParam[] => {
    const type = String(b.type ?? "").toUpperCase();
    if (type === "COPY_CODE") return [{ index, type: "copy_code", text: b.text ?? "" }];
    if (type === "URL" && b.url?.includes("{{")) return [{ index, type: "url", text: b.text ?? "" }];
    return [];
  });
}

export type TemplateValues = {
  header: Record<string, string>;
  body: Record<string, string>;
  mediaUrl: string;
  mediaName: string;
  buttons: Record<number, string>;
};

export const emptyTemplateValues = (): TemplateValues => ({ header: {}, body: {}, mediaUrl: "", mediaName: "", buttons: {} });

export function templateFields(template?: WhatsAppTemplateItem | null) {
  const header = template?.components?.find((c) => c.type?.toUpperCase() === "HEADER");
  const format = String(header?.format ?? "TEXT").toUpperCase();
  const media = getTemplateHeaderMediaFormat(template);
  return {
    media,
    /** LOCATION and any future header format we cannot fill. */
    unsupported: !media && format !== "TEXT",
    headerKeys: format === "TEXT" ? extractTemplateVariables(header?.text) : [],
    bodyKeys: getTemplateBodyVariables(template),
    buttons: getTemplateButtonParams(template),
  };
}

const fillText = (text: string | undefined, values: Record<string, string>) =>
  (text ?? "").replace(/\{\{([^}]+)\}\}/g, (match, key: string) => values[key.trim()]?.trim() || match);

export function templatePreview(template: WhatsAppTemplateItem, values: TemplateValues): string {
  const text = (type: string) => template.components?.find((c) => c.type?.toUpperCase() === type)?.text;
  const header = templateFields(template).media ? "" : fillText(text("HEADER"), values.header);
  return [header, fillText(text("BODY"), values.body)].filter(Boolean).join("\n\n");
}

/**
 * The `{content, template_params}` of a template message, or null while something required is empty.
 * `processed_params` is Chatwoot's shape. `parameters` is the same data in Meta's component format,
 * which Pulsar's sender prefers: it carries buttons, document names and named variables.
 */
export function buildTemplateMessage(template: WhatsAppTemplateItem, values: TemplateValues) {
  const { media, unsupported, headerKeys, bodyKeys, buttons } = templateFields(template);
  const mediaUrl = values.mediaUrl.trim();
  if (
    unsupported ||
    (media && !/^https?:\/\/\S+$/i.test(mediaUrl)) ||
    headerKeys.some((k) => !values.header[k]?.trim()) ||
    bodyKeys.some((k) => !values.body[k]?.trim()) ||
    buttons.some((b) => !values.buttons[b.index]?.trim())
  )
    return null;

  const processed: Record<string, unknown> = {};
  const parameters: Record<string, unknown>[] = [];
  const textParams = (keys: string[], source: Record<string, string>) =>
    [...keys]
      .sort((a, b) => a.localeCompare(b, "en", { numeric: true }))
      .map((k) => ({ type: "text", text: source[k].trim(), ...(/^\d+$/.test(k) ? {} : { parameter_name: k }) }));
  const pick = (keys: string[], source: Record<string, string>) => Object.fromEntries(keys.map((k) => [k, source[k].trim()]));

  if (media) {
    const kind = media.toLowerCase();
    const name = media === "DOCUMENT" ? values.mediaName.trim() : "";
    processed.header = { media_url: mediaUrl, media_type: kind, ...(name ? { media_name: name } : {}) };
    parameters.push({ type: "header", parameters: [{ type: kind, [kind]: { link: mediaUrl, ...(name ? { filename: name } : {}) } }] });
  } else if (headerKeys.length) {
    processed.header = pick(headerKeys, values.header);
    parameters.push({ type: "header", parameters: textParams(headerKeys, values.header) });
  }
  if (bodyKeys.length) {
    processed.body = pick(bodyKeys, values.body);
    parameters.push({ type: "body", parameters: textParams(bodyKeys, values.body) });
  }
  if (buttons.length) {
    // Indexed by button position, with holes for buttons that take no value (Chatwoot's shape).
    const list: ({ type: string; parameter: string } | null)[] = Array(buttons[buttons.length - 1].index + 1).fill(null);
    for (const b of buttons) {
      const value = values.buttons[b.index].trim();
      list[b.index] = { type: b.type, parameter: value };
      parameters.push({
        type: "button",
        sub_type: b.type,
        index: String(b.index),
        parameters: [b.type === "url" ? { type: "text", text: value } : { type: "coupon_code", coupon_code: value }],
      });
    }
    processed.buttons = list;
  }
  return {
    content: templatePreview(template, values) || template.name,
    template_params: {
      name: template.name,
      namespace: template.namespace,
      category: template.category,
      language: template.language || "en",
      processed_params: processed,
      parameters,
    },
  };
}
