import { describe, expect, test } from "bun:test";
import { buildBulkArticlePayload, totalMatchingFromMeta } from "./articleBulk";

describe("articleBulk (#16703)", () => {
  test("builds explicit ids or select_all filter payload", () => {
    expect(buildBulkArticlePayload({ articleIds: [1, 2], selectAll: false })).toEqual({ ids: [1, 2] });
    expect(
      buildBulkArticlePayload({
        articleIds: [1, 2],
        selectAll: true,
        filters: { locale: "en", status: "published", query: " billing " },
      })
    ).toEqual({
      select_all: true,
      filters: {
        locale: "en",
        status: "published",
        author_id: undefined,
        category_slug: undefined,
        query: "billing",
      },
    });
  });

  test("resolves matching count from portal meta per tab", () => {
    const meta = { all_articles_count: 100, published_count: 60, draft_articles_count: 30, archived_articles_count: 10, articles_count: 85 };
    expect(totalMatchingFromMeta(meta, "published")).toBe(60);
    expect(totalMatchingFromMeta(meta, "draft")).toBe(30);
    expect(totalMatchingFromMeta(meta, "archived")).toBe(10);
    expect(totalMatchingFromMeta(meta, "all")).toBe(85);
  });
});
