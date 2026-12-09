import { describe, expect, test } from "bun:test";
import { applyConversationRoleFilter } from "./conversationRole";

describe("applyConversationRoleFilter (#16976)", () => {
  const unassignedConv = {
    meta: { sender: { id: 1, name: "C", email: null, phone_number: null }, participant_ids: [12] },
  };
  const assignedOtherConv = {
    meta: {
      sender: { id: 1, name: "C", email: null, phone_number: null },
      assignee: { id: 99, name: "Other", available_name: "Other", email: "o@x", role: "agent", availability_status: "online" },
      participant_ids: [12],
    },
  };

  test("allows participating agent added to an unassigned or other-assigned conversation", () => {
    expect(applyConversationRoleFilter(unassignedConv, ["conversation_participating_manage"], 12)).toBe(true);
    expect(applyConversationRoleFilter(assignedOtherConv, ["conversation_participating_manage"], 12)).toBe(true);
    expect(applyConversationRoleFilter(assignedOtherConv, ["conversation_participating_manage"], 44)).toBe(false);
  });

  test("combines unassigned and participating permissions independently", () => {
    expect(
      applyConversationRoleFilter(
        assignedOtherConv,
        ["conversation_unassigned_manage", "conversation_participating_manage"],
        12,
      ),
    ).toBe(true);
    expect(
      applyConversationRoleFilter(
        unassignedConv,
        ["conversation_unassigned_manage"],
        44,
      ),
    ).toBe(true);
  });
});
