import DOMPurify from "dompurify";
import { useEffect, useRef } from "react";
import { makeEmailTextReadable } from "~/lib/emailContrast";

export function EmailMessage({ html }: { html: string }) {
  const root = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const element = root.current;
    if (!element) return;
    const render = () => {
      // Do not fetch sender-controlled tracking pixels, stylesheets or external CSS.
      const fragment = DOMPurify.sanitize(html, {
        RETURN_DOM_FRAGMENT: true,
        ALLOWED_TAGS: ["p", "div", "span", "a", "br", "b", "strong", "i", "em", "u", "s", "blockquote", "ul", "ol", "li", "table", "tbody", "thead", "tr", "td", "th", "pre", "code", "h1", "h2", "h3", "h4", "hr"],
        ALLOWED_ATTR: ["style", "href", "colspan", "rowspan"],
      });
      if (!fragment) return;
      for (const node of fragment.querySelectorAll<HTMLElement>("[style]")) {
        const color = node.style.color;
        const background = node.style.backgroundColor;
        node.removeAttribute("style");
        if (color) node.style.color = color;
        if (background) node.style.backgroundColor = background;
      }
      for (const link of fragment.querySelectorAll("a")) {
        link.target = "_blank";
        link.rel = "noopener noreferrer";
      }
      element.replaceChildren(fragment);
      makeEmailTextReadable(element);
    };
    render();
    const observer = new MutationObserver(render);
    observer.observe(document.documentElement, { attributeFilter: ["class"] });
    return () => observer.disconnect();
  }, [html]);
  return <div ref={root} className="break-words overflow-x-auto text-sm leading-relaxed [&_a]:underline" />;
}
