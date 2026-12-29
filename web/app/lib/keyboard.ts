// Firefox on macOS also reports AltGraph for Option shortcuts.
export function isAltGraphEvent(event: Partial<Pick<KeyboardEvent, "getModifierState">>, platform = navigator.platform) {
  return platform === "Win32" && event.getModifierState?.("AltGraph") === true;
}
