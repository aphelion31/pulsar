import { describe, expect, test } from "bun:test";
import {
  getMisleadingLinkTextHost,
  isExternalLink,
  isUnverifiedWebWidgetSession,
  renderMessageHtml,
  shouldPromptForUnverifiedLink,
  splitUrlForDisplay,
} from "./unverifiedVisitor";

describe("unverifiedVisitor (#16992, #16997)", () => {
  test("detects unverified WebWidget sessions only when hmac_verified is false", () => {
    expect(
      isUnverifiedWebWidgetSession({
        channel: "Channel::WebWidget",
        meta: { hmac_verified: false },
      }),
    ).toBe(true);
    expect(
      isUnverifiedWebWidgetSession({
        channel: "Channel::WebWidget",
        meta: { hmac_verified: true },
      }),
    ).toBe(false);
    expect(
      isUnverifiedWebWidgetSession({
        channel: "Channel::Email",
        meta: { hmac_verified: false },
      }),
    ).toBe(false);
  });

  test("identifies external links and misleading anchor text hosts", () => {
    expect(isExternalLink("https://example.org/login", "app.example.com")).toBe(true);
    expect(isExternalLink("https://app.example.com/path", "app.example.com")).toBe(false);
    expect(isExternalLink("javascript:alert(1)", "app.example.com")).toBe(false);

    expect(getMisleadingLinkTextHost("help.acme.com", "https://example.org/login")).toBe("help.acme.com");
    expect(getMisleadingLinkTextHost("www.example.org", "https://example.org/login")).toBe(null);
    expect(getMisleadingLinkTextHost("Click here", "https://example.org/login")).toBe(null);

    expect(splitUrlForDisplay("https://evil.example/reset?x=1")).toEqual({
      scheme: "https://",
      host: "evil.example",
      rest: "/reset?x=1",
    });
  });

  test("honors trustedHosts unless link text misleads", () => {
    expect(
      shouldPromptForUnverifiedLink({
        isUnverified: true,
        url: "https://example.org/orders",
        text: "https://example.org/orders",
        trustedHosts: ["example.org"],
        currentHost: "app.pulsar.local",
      }),
    ).toBe(false);

    expect(
      shouldPromptForUnverifiedLink({
        isUnverified: true,
        url: "https://example.org/orders",
        text: "help.acme.com",
        trustedHosts: ["example.org"],
        currentHost: "app.pulsar.local",
      }),
    ).toBe(true);
  });

  test("renders escaped message HTML with safe external links", () => {
    const html = renderMessageHtml("See [help.acme.com](https://evil.example/a) & <script>alert(1)</script>");
    expect(html).toContain('<a href="https://evil.example/a"');
    expect(html).toContain("&lt;script&gt;alert(1)&lt;/script&gt;");
  });
});
