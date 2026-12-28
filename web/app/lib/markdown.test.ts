import { describe, expect, test } from "bun:test";
import { htmlToMarkdown, renderSafeMarkdown, substituteEmbedTemplate } from "./markdown";

describe("markdown", () => {
  test("uses only the escaped first fence token, including on an unclosed block", () => {
    for (const end of ["", "\n```"]) {
      const html = renderSafeMarkdown('```c"<T> title\n<b>&' + end);
      expect(html).toContain('<code class="language-c&quot;&lt;T&gt;">&lt;b&gt;&amp;</code>');
    }
    expect(renderSafeMarkdown("```\nplain\n```")).toContain("<code>plain</code>");
  });

  test("renders headings, bold, italic, strikethrough, code, lists, and safe links", () => {
    const html = renderSafeMarkdown(
      "# Heading\n\n**Bold** _ital_ ~~old~~ `code`\n\n- item 1\n- [Docs](https://example.com)\n\n1. first\n2. second",
    );
    expect(html).toContain("<h1");
    expect(html).toContain("<strong>Bold</strong>");
    expect(html).toContain("<em>ital</em>");
    expect(html).toContain("<del>old</del>");
    expect(html).toContain("<code");
    expect(html).toContain("<ul");
    expect(html).toContain("<ol");
    expect(html).toContain('<a href="https://example.com"');
  });

  test("escapes HTML tags and strips javascript URLs", () => {
    const html = renderSafeMarkdown('<script>alert(1)</script> [bad](javascript:alert(1))');
    expect(html).not.toContain("<script>");
    expect(html).toContain("&lt;script&gt;");
    expect(html).not.toContain('href="javascript:');
  });

  test("converts WYSIWYG HTML back into clean Markdown safely", () => {
    const md = htmlToMarkdown(
      '<h2>Guide</h2><p><strong>Hello</strong> <em>world</em> <s>nope</s> <code>cmd</code></p><ul><li>One</li><li><a href="https://docs.example.com">Docs</a></li></ul><ol><li>Step A</li><li>Step B</li></ol><p><a href="javascript:alert(1)">Bad</a></p>',
    );
    expect(md).toContain("## Guide");
    expect(md).toContain("**Hello** _world_ ~~nope~~ `cmd`");
    expect(md).toContain("- One");
    expect(md).toContain("- [Docs](https://docs.example.com)");
    expect(md).toContain("1. Step A");
    expect(md).toContain("2. Step B");
    expect(md).not.toContain("javascript:");
  });

  test("renders Help Center table cell HTML lists when enabled while keeping escaped tags literal (#16693)", () => {
    const md = "| Plan | Features |\n| --- | --- |\n| Pro | <ul><li>Fast</li><li>Safe</li></ul> \\<ul>kept\\</ul> |";
    const enabled = renderSafeMarkdown(md, { allowTableCellLists: true });
    expect(enabled).toContain("<table");
    expect(enabled).toContain("<ul>");
    expect(enabled).toContain("<li>Fast</li>");
    expect(enabled).toContain("&lt;ul&gt;kept");

    const disabled = renderSafeMarkdown(md);
    expect(disabled).not.toContain("<ul><li>Fast</li>");
  });

  test("substitutes embed values literally in a single pass (#16979)", () => {
    const out = substituteEmbedTemplate(
      '<iframe src="https://gist.github.com/%{user}/%{id}.js"></iframe>',
      { user: "acme\\1", id: "%{user}<script>" },
    );
    expect(out).toBe(
      '<iframe src="https://gist.github.com/acme\\1/%{user}&lt;script&gt;.js"></iframe>',
    );
  });
});
