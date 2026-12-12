import { describe, expect, test } from "bun:test";
import {
  buildWhatsAppTemplateActionParam,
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
