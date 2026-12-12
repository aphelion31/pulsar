export type WhatsAppTemplateComponent = {
  type?: string;
  format?: string;
  text?: string;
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
