import { describe, expect, test } from "bun:test";
import {
  buildTemplateMessage,
  buildWhatsAppTemplateActionParam,
  emptyTemplateValues,
  extractTemplateVariables,
  getApprovedTemplates,
  isWhatsAppTemplateActionComplete,
  type WhatsAppTemplateItem,
} from "./whatsappTemplate";

describe("whatsappTemplate (#16767)", () => {
  const templates: WhatsAppTemplateItem[] = [
    {
      name: "order_ready",
      status: "APPROVED",
      language: "en",
      category: "UTILITY",
      components: [
        { type: "HEADER", format: "IMAGE" },
        { type: "BODY", text: "Hi {{1}}, your order {{ 2 }} is ready." },
      ],
    },
    {
      name: "pending_tpl",
      status: "PENDING",
      language: "en",
      components: [{ type: "BODY", text: "Pending" }],
    },
  ];

  test("extracts unique variables and filters approved templates", () => {
    expect(extractTemplateVariables("Hi {{ 1 }}, order {{2}} ({{1}})")).toEqual(["1", "2"]);
    expect(getApprovedTemplates({ id: 7, name: "WA", message_templates: templates }).map((t) => t.name)).toEqual([
      "order_ready",
    ]);
  });

  test("validates completeness of body and media header params", () => {
    const valid = buildWhatsAppTemplateActionParam(
      7,
      templates[0],
      { "1": "{{contact.name}}", "2": "ORD-9" },
      {},
      "https://example.com/img.png"
    );
    expect(isWhatsAppTemplateActionComplete(valid, templates)).toBe(true);

    const missingMedia = buildWhatsAppTemplateActionParam(
      7,
      templates[0],
      { "1": "Priya", "2": "ORD-9" },
      {},
      ""
    );
    expect(isWhatsAppTemplateActionComplete(missingMedia, templates)).toBe(false);
  });
});

describe("buildTemplateMessage", () => {
  const tpl: WhatsAppTemplateItem = {
    name: "invite",
    language: "id",
    components: [
      { type: "HEADER", format: "DOCUMENT" },
      { type: "BODY", text: "Halo {{10}} {{2}}" },
      {
        type: "BUTTONS",
        buttons: [
          { type: "QUICK_REPLY", text: "Ya" },
          { type: "URL", text: "Buka", url: "https://x.test/{{1}}" },
          { type: "COPY_CODE", text: "Salin" },
        ],
      },
    ],
  };
  const values = {
    ...emptyTemplateValues(),
    body: { "10": "A", "2": "B" },
    mediaUrl: "https://x.test/a.pdf",
    mediaName: "a.pdf",
    buttons: { 1: "abc", 2: "SAVE10" },
  };

  test("builds Chatwoot processed_params and ordered Meta components", () => {
    const out = buildTemplateMessage(tpl, values)!.template_params;
    expect(out.processed_params).toEqual({
      header: { media_url: "https://x.test/a.pdf", media_type: "document", media_name: "a.pdf" },
      body: { "10": "A", "2": "B" },
      buttons: [null, { type: "url", parameter: "abc" }, { type: "copy_code", parameter: "SAVE10" }],
    });
    expect(out.parameters[1]).toEqual({ type: "body", parameters: [{ type: "text", text: "B" }, { type: "text", text: "A" }] });
    expect(out.parameters[3]).toEqual({ type: "button", sub_type: "copy_code", index: "2", parameters: [{ type: "coupon_code", coupon_code: "SAVE10" }] });
  });

  test("is null while a button or media value is missing, and names non-numeric variables", () => {
    expect(buildTemplateMessage(tpl, { ...values, buttons: { 1: "abc" } })).toBe(null);
    expect(buildTemplateMessage(tpl, { ...values, mediaUrl: "nope" })).toBe(null);
    const named = buildTemplateMessage(
      { name: "n", components: [{ type: "BODY", text: "Hi {{name}}" }] },
      { ...emptyTemplateValues(), body: { name: "Ana" } },
    )!;
    expect(named.content).toBe("Hi Ana");
    expect(named.template_params.parameters).toEqual([{ type: "body", parameters: [{ type: "text", text: "Ana", parameter_name: "name" }] }]);
  });
});
