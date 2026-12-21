import { expect, test } from "bun:test";
import { assignmentAlertId, pairAssignmentAlert } from "./assignmentAudio";
import { conversationSortSections, restoreConversationFilters } from "./conversationFilters";
import { isAltGraphEvent } from "./keyboard";
import { groupWithNext } from "./messageGrouping";
import { readableTextColor } from "./emailContrast";

test("assignment notification is opt-in, scoped, and respects visibility", () => {
  const data = { account_id: 5, notification: { notification_type: "conversation_assignment", primary_actor: { id: 12 }, user: { id: 7 } } };
  const alert = (enabled: boolean, hidden: boolean, always: boolean, selected?: number, account = 5) =>
    assignmentAlertId(data, { alert_on_conversation_assignment: enabled, always_play_audio_alert: always }, account, 7, hidden, selected);
  expect(alert(true, true, false, 12)).toBe(12);
  expect(alert(false, true, true)).toBe(undefined);
  expect(alert(true, false, false)).toBe(undefined);
  expect(alert(true, false, true, 12)).toBe(undefined);
  expect(alert(true, false, true, 30)).toBe(12);
  expect(alert(true, true, true, undefined, 6)).toBe(undefined);
  data.notification.notification_type = "conversation_mention";
  expect(alert(true, true, true)).toBe(undefined);
});

test("pairs handoff and assignment in either order, not repeat assignments", () => {
  for (const [first, second] of [["assignment", "handoff"], ["handoff", "assignment"]] as const) {
    const seen = new Map();
    expect(pairAssignmentAlert(seen, 12, first, 0)).toBe(false);
    expect(pairAssignmentAlert(seen, 12, second, 2000)).toBe(true);
    expect(pairAssignmentAlert(seen, 12, "assignment", 13000)).toBe(false);
  }
  const seen = new Map();
  expect(pairAssignmentAlert(seen, 12, "assignment", 0)).toBe(false);
  expect(pairAssignmentAlert(seen, 12, "assignment", 5000)).toBe(false);
});

test("sort groups follow flags and restore a valid saved order and status", () => {
  expect(conversationSortSections(true).map(({ title }) => title)).toEqual([
    "Last activity", "Last message", "Date created", "Priority", "Unread count", "Pending response",
  ]);
  expect(conversationSortSections(false).map(({ title }) => title)).not.toContain("Last message");
  const saved = { status: "pending", order_by: "last_message_at_asc" };
  expect(restoreConversationFilters(saved, true)).toEqual(saved);
  expect(restoreConversationFilters(saved, false)).toEqual({ status: "pending", order_by: "last_activity_at_desc" });
});

test("only Windows AltGraph character events bypass shortcuts", () => {
  for (const key of ["ą", "ę", "ł", "k"]) {
    const event = { key, getModifierState: (modifier: string) => modifier === "AltGraph" };
    expect(isAltGraphEvent(event, "Win32")).toBe(true);
    expect(isAltGraphEvent(event, "MacIntel")).toBe(false);
    expect(isAltGraphEvent(event, "Linux x86_64")).toBe(false);
  }
  expect(isAltGraphEvent({ getModifierState: () => false }, "Win32")).toBe(false);
  expect(isAltGraphEvent({}, "Win32")).toBe(false);
});

test("a private note does not hide the preceding public reply footer", () => {
  const first = { message_type: 1, created_at: 60, private: false, sender: { id: 1, type: "user" } };
  expect(groupWithNext(first, { ...first, created_at: 90 })).toBe(true);
  expect(groupWithNext(first, { ...first, created_at: 90, private: true })).toBe(false);
  expect(groupWithNext(first, { ...first, created_at: 120 })).toBe(false);
});

test("email text retains readable colors and corrects low contrast on both themes", () => {
  const dark = "rgb(39, 42, 45)";
  const light = "rgb(232, 232, 236)";
  expect(readableTextColor("rgb(33, 33, 33)", dark)).toBe("rgb(222, 222, 222)");
  expect(readableTextColor("rgb(33, 33, 33)", light)).toBe("rgb(33, 33, 33)");
  expect(readableTextColor("rgb(0, 0, 255)", dark)).toBe("rgb(140, 140, 255)");
  expect(readableTextColor("rgb(153, 153, 153)", light)).toBe("rgb(99, 99, 99)");
  expect(readableTextColor("rgb(254, 244, 234)", light)).toBe("rgb(102, 98, 94)");
  expect(readableTextColor("rgb(187, 187, 187)", "rgb(119, 119, 119)")).toBe("rgb(0, 0, 0)");
});
