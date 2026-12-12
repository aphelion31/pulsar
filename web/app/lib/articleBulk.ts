export type ArticleBulkFilters = {
  locale?: string;
  status?: string;
  authorId?: number;
  categorySlug?: string;
  query?: string;
};

export function buildBulkArticlePayload(input: {
  articleIds: number[];
  selectAll: boolean;
  filters?: ArticleBulkFilters;
}) {
  if (!input.selectAll) {
    return { ids: input.articleIds };
  }
  const f = input.filters || {};
  return {
    select_all: true,
    filters: {
      locale: f.locale,
      status: f.status && f.status !== "all" ? f.status : undefined,
      author_id: f.authorId,
      category_slug: f.categorySlug,
      query: f.query?.trim() ? f.query.trim() : undefined,
    },
  };
}

export function totalMatchingFromMeta(
  meta: {
    all_articles_count?: number;
    published_count?: number;
    draft_articles_count?: number;
    archived_articles_count?: number;
    articles_count?: number;
  } | null,
  tab?: string
): number {
  if (!meta) return 0;
  if (tab === "published") return meta.published_count ?? meta.articles_count ?? 0;
  if (tab === "draft") return meta.draft_articles_count ?? meta.articles_count ?? 0;
  if (tab === "archived") return meta.archived_articles_count ?? meta.articles_count ?? 0;
  return meta.articles_count ?? meta.all_articles_count ?? 0;
}
