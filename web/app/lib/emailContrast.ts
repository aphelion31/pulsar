import { getContrast, hsla, mix, parseToHsla, parseToRgba, readableColorIsBlack } from "color2k";

export function readableTextColor(color: string, surface: string) {
  if (getContrast(color, surface) >= 3) return color;
  const dark = !readableColorIsBlack(surface);
  const [hue, saturation, lightness, alpha] = parseToHsla(color);
  const start = dark && lightness < 0.5 ? hsla(hue, saturation, 1 - lightness, alpha) : color;
  let readable = start;
  if (alpha > 0) {
    for (let step = 1; step <= 20 && getContrast(readable, surface) < 4.5; step++) {
      readable = mix(start, dark ? "#fff" : "#000", step / 20);
    }
  }
  const [r, g, b, a] = parseToRgba(readable);
  return a === 1 ? `rgb(${r}, ${g}, ${b})` : `rgba(${r}, ${g}, ${b}, ${a})`;
}

export function makeEmailTextReadable(root: HTMLElement) {
  let surface: string | undefined;
  for (let node: HTMLElement | null = root; node; node = node.parentElement) {
    const color = getComputedStyle(node).backgroundColor;
    if (color.startsWith("rgb(")) { surface = color; break; }
  }
  if (!surface) return;
  const themeColor = getComputedStyle(root).color;
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
  const desired = new Map<HTMLElement, string>();
  while (walker.nextNode()) {
    const element = walker.currentNode.parentElement;
    if (!element || element === root || !walker.currentNode.nodeValue?.trim() || desired.has(element)) continue;
    const { color } = getComputedStyle(element);
    if (!color.startsWith("rgb")) continue;
    let background: string | undefined;
    for (let node: HTMLElement | null = element; node && node !== root; node = node.parentElement) {
      const { backgroundColor } = getComputedStyle(node);
      if (backgroundColor !== "rgba(0, 0, 0, 0)") { background = backgroundColor; break; }
    }
    desired.set(element, !background ? readableTextColor(color, surface) :
      color === themeColor && background.startsWith("rgb(") && getContrast(color, background) < 3
        ? (readableColorIsBlack(background) ? "#000" : "#fff") : color);
  }
  for (const [element, color] of desired) {
    if (getComputedStyle(element).color !== color) element.style.setProperty("color", color, "important");
  }
}
