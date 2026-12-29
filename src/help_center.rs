use crate::common::*;
use crate::tenant::Db;
use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use serde_json::{Value, json};
use std::collections::HashMap;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/portals", get(portals_index).post(portal_create))
        .route(
            "/portals/{portal}",
            get(portal_show)
                .patch(portal_update)
                .put(portal_update)
                .delete(portal_delete),
        )
        .route(
            "/portals/{portal}/archive",
            axum::routing::patch(portal_archive),
        )
        .route(
            "/portals/{portal}/logo",
            axum::routing::delete(portal_logo_delete),
        )
        .route(
            "/portals/{portal}/remove_locale",
            axum::routing::delete(portal_remove_locale),
        )
        .route(
            "/portals/{portal}/send_instructions",
            post(portal_send_instructions),
        )
        .route("/portals/{portal}/ssl_status", get(portal_ssl_status))
        .route(
            "/portals/{portal}/categories",
            get(categories_index).post(category_create),
        )
        .route(
            "/portals/{portal}/categories/reorder",
            post(category_reorder),
        )
        .route(
            "/portals/{portal}/categories/{id}",
            get(category_show)
                .patch(category_update)
                .put(category_update)
                .delete(category_delete),
        )
        .route(
            "/portals/{portal}/articles",
            get(articles_index).post(article_create),
        )
        .route("/portals/{portal}/articles/reorder", post(article_reorder))
        .route(
            "/portals/{portal}/articles/bulk_actions/update_status",
            axum::routing::patch(articles_bulk_update_status),
        )
        .route(
            "/portals/{portal}/articles/bulk_actions/update_category",
            axum::routing::patch(articles_bulk_update_category),
        )
        .route(
            "/portals/{portal}/articles/bulk_actions/delete_articles",
            axum::routing::delete(articles_bulk_delete),
        )
        .route(
            "/portals/{portal}/articles/bulk_actions/translate",
            post(articles_bulk_translate),
        )
        .route("/search/articles", get(search_articles))
        .route(
            "/portals/{portal}/articles/{id}",
            get(article_show)
                .patch(article_update)
                .put(article_update)
                .delete(article_delete),
        )
        .route(
            "/portals/{portal}/articles/{id}/preview_token",
            get(article_preview_token),
        )
        .route("/portals/{portal}/articles/{id}/edit", get(article_show))
        .route(
            "/portals/{portal}/articles/{id}/versions",
            get(article_versions_index),
        )
        .route(
            "/portals/{portal}/articles/{id}/versions/{version_id}",
            get(article_versions_show),
        )
        .route(
            "/portals/{portal}/articles/{id}/versions/{version_id}/restore",
            post(article_versions_restore),
        )
}
pub fn public_routes() -> Router<AppState> {
    Router::new()
        .route("/hc/{portal}", get(public_redirect))
        .route("/hc/{portal}/unlock", post(public_portal_unlock))
        .route("/hc/{portal}/sitemap.xml", get(public_sitemap))
        .route("/hc/{portal}/{locale}", get(public_portal))
        .route("/hc/{portal}/{locale}/search", get(public_search))
        .route("/hc/{portal}/{locale}/categories", get(public_categories))
        .route(
            "/hc/{portal}/{locale}/categories.json",
            get(public_categories),
        )
        .route(
            "/hc/{portal}/{locale}/categories/{category}",
            get(public_category_show),
        )
        .route("/hc/{portal}/{locale}/articles", get(public_articles))
        .route("/hc/{portal}/{locale}/articles.json", get(public_articles))
        .route(
            "/hc/{portal}/{locale}/categories/{category}/articles",
            get(public_category_articles),
        )
        .route("/hc/{portal}/articles/{slug}", get(public_article))
}
type Params = HashMap<String, String>;
fn page(q: &Params) -> i64 {
    q.get("page")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(1)
        .clamp(1, 1_000_000)
}
fn data<'a>(body: &'a Value, key: &str) -> Result<&'a Value, ApiError> {
    body.get(key)
        .filter(|v| v.is_object())
        .ok_or_else(|| ApiError::bad(format!("{key} is required")))
}
fn text<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
}
fn valid_slug(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        && !["search", "articles", "categories"].contains(&s)
}
async fn portal(db: &Db, account: i64, slug: &str) -> Result<Value, ApiError> {
    Ok(
        sqlx::query_scalar("SELECT to_jsonb(p) FROM portals p WHERE account_id=$1 AND slug=$2")
            .bind(account)
            .bind(slug)
            .fetch_one(db)
            .await?,
    )
}
enum PublicPortalError {
    Suspended,
    Api(ApiError),
}

impl From<ApiError> for PublicPortalError {
    fn from(error: ApiError) -> Self {
        Self::Api(error)
    }
}

impl From<sqlx::Error> for PublicPortalError {
    fn from(error: sqlx::Error) -> Self {
        Self::Api(error.into())
    }
}

impl IntoResponse for PublicPortalError {
    fn into_response(self) -> Response {
        match self {
            Self::Suspended => {
                (StatusCode::NOT_FOUND, [(header::CACHE_CONTROL, "no-store")]).into_response()
            }
            Self::Api(error) => error.into_response(),
        }
    }
}

async fn public_portal_row(db: &Db, slug: &str) -> Result<Value, PublicPortalError> {
    let (portal, status): (Value, Option<i32>) = sqlx::query_as(
        "SELECT to_jsonb(p), a.status FROM portals p JOIN accounts a ON a.id=p.account_id WHERE p.slug=$1 AND p.archived IS NOT TRUE",
    )
    .bind(slug)
    .fetch_one(db)
    .await?;
    if status != Some(0) {
        return Err(PublicPortalError::Suspended);
    }
    Ok(portal)
}
fn id(v: &Value) -> i64 {
    v["id"].as_i64().unwrap_or_default()
}
fn default_locale(p: &Value) -> &str {
    p["config"]["default_locale"].as_str().unwrap_or("en")
}
async fn portal_json(
    db: &Db,
    p: &Value,
    user: i64,
    count_articles: bool,
    locale: Option<&str>,
) -> Result<Value, ApiError> {
    let pid = id(p);
    let counts: (i64, i64, i64, i64, i64) = if count_articles {
        sqlx::query_as("SELECT count(*), count(*) FILTER (WHERE status=2), count(*) FILTER (WHERE status=1), count(*) FILTER (WHERE status=0), count(*) FILTER (WHERE author_id=$2) FROM articles WHERE portal_id=$1 AND ($3::text IS NULL OR locale=$3)").bind(pid).bind(user).bind(locale).fetch_one(db).await?
    } else {
        (0, 0, 0, 0, 0)
    };
    let categories: i64 = sqlx::query_scalar("SELECT count(*) FROM categories WHERE portal_id=$1")
        .bind(pid)
        .fetch_one(db)
        .await?;
    let config = &p["config"];
    let default = default_locale(p);
    let locales = config["allowed_locales"]
        .as_array()
        .cloned()
        .unwrap_or_else(|| vec![json!("en")]);
    let mut allowed = Vec::new();
    for l in locales {
        if let Some(l) = l.as_str() {
            let ac: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM articles WHERE portal_id=$1 AND locale=$2",
            )
            .bind(pid)
            .bind(l)
            .fetch_one(db)
            .await?;
            let cc: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM categories WHERE portal_id=$1 AND locale=$2",
            )
            .bind(pid)
            .bind(l)
            .fetch_one(db)
            .await?;
            allowed.push(json!({"code":l,"articles_count":ac,"categories_count":cc,"draft":config["draft_locales"].as_array().is_some_and(|a| a.contains(&json!(l)))}));
        }
    }
    let mut meta = json!({"all_articles_count":counts.0,"archived_articles_count":counts.1,"published_count":counts.2,"draft_articles_count":counts.3,"categories_count":categories,"default_locale":default});
    if counts.0 > 0 {
        meta["mine_articles_count"] = json!(counts.4);
    }
    let logo_row: Option<(i64, String)> = sqlx::query_as(
        "SELECT b.id::bigint, b.filename
         FROM active_storage_attachments a
         JOIN active_storage_blobs b ON b.id = a.blob_id
         WHERE a.record_type = 'Portal' AND a.record_id = $1 AND a.name = 'logo'
         ORDER BY a.id DESC LIMIT 1",
    )
    .bind(pid)
    .fetch_optional(db)
    .await?;
    let logo = logo_row.map(|(bid, fname)| json!({ "url": crate::storage::blob_url(bid, &fname) }));
    Ok(
        json!({"id":pid,"color":p["color"],"custom_domain":p["custom_domain"],"header_text":p["header_text"],"homepage_link":p["homepage_link"],"name":p["name"],"page_title":p["page_title"],"slug":p["slug"],"archived":p["archived"],"account_id":p["account_id"],"logo":logo,"config":{"allowed_locales":allowed,"default_locale":default,"layout":config["layout"].as_str().unwrap_or("classic"),"visibility":portal_visibility(p),"social_profiles":config["social_profiles"].as_object().cloned().unwrap_or_default(),"footer_text":config.get("footer_text").cloned().unwrap_or(Value::Null),"footer_columns":config.get("footer_columns").and_then(Value::as_array).cloned().unwrap_or_default(),"locale_translations":config["locale_translations"].as_object().cloned().unwrap_or_default(),"popular_content":config["popular_content"].as_object().cloned().unwrap_or_default(),"analytics":config["analytics"].as_object().cloned().unwrap_or_default(),"disable_search_indexing":config["disable_search_indexing"].as_bool().unwrap_or(false)},"meta":meta}),
    )
}
async fn category_json(
    db: &Db,
    c: &Value,
    locale: Option<&str>,
    public: bool,
) -> Result<Value, ApiError> {
    let cid = id(c);
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM articles WHERE category_id=$1 AND portal_id=$4 AND ($2::text IS NULL OR locale=$2) AND (NOT $3 OR status=1)",
    )
    .bind(cid)
    .bind(locale)
    .bind(public)
    .bind(c["portal_id"].as_i64())
    .fetch_one(db)
    .await?;
    if public {
        return Ok(
            json!({"name":c["name"],"slug":c["slug"],"locale":c["locale"],"description":c["description"],"position":c["position"],"meta":{"articles_count":count}}),
        );
    }
    let related: Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('id',c.id,'name',c.name,'slug',c.slug,'locale',c.locale,'description',c.description,'position',c.position,'account_id',c.account_id) FROM categories c JOIN related_categories r ON r.related_category_id=c.id WHERE r.category_id=$1").bind(cid).fetch_all(db).await?;
    let mut out = json!({"id":cid,"name":c["name"],"slug":c["slug"],"locale":c["locale"],"description":c["description"],"position":c["position"],"account_id":c["account_id"],"icon":c["icon"],"icon_color":c["icon_color"],"related_categories":if related.is_empty(){Value::Null}else{json!(related)},"meta":{"articles_count":count}});
    for (key, col) in [
        ("parent_category", "parent_category_id"),
        ("root_category", "associated_category_id"),
    ] {
        if let Some(v) = c[col].as_i64() {
            let row:Option<Value>=sqlx::query_scalar("SELECT jsonb_build_object('id',id,'name',name,'slug',slug,'locale',locale,'description',description,'position',position,'account_id',account_id) FROM categories WHERE id=$1 AND portal_id=$2").bind(v).bind(c["portal_id"].as_i64()).fetch_optional(db).await?;
            if let Some(row) = row {
                out[key] = row;
            }
        }
    }
    Ok(out)
}
async fn article_json(db: &Db, a: &Value, public: bool) -> Result<Value, ApiError> {
    let category: Option<Value> =
        sqlx::query_scalar("SELECT to_jsonb(c) FROM categories c WHERE id=$1 AND portal_id=$2")
            .bind(a["category_id"].as_i64())
            .bind(a["portal_id"].as_i64())
            .fetch_optional(db)
            .await?;
    let c = category.unwrap_or(Value::Null);
    let status = match a["status"].as_i64() {
        Some(1) => "published",
        Some(2) => "archived",
        _ => "draft",
    };
    let author:Option<Value>=sqlx::query_scalar("SELECT jsonb_build_object('id',u.id,'name',u.name,'available_name',COALESCE(NULLIF(u.display_name,''),u.name),'email',u.email,'provider',u.provider,'auto_offline',false,'confirmed',u.confirmed_at IS NOT NULL,'thumbnail','', 'account_id',$2::bigint, 'role',CASE WHEN au.role=1 THEN 'administrator' ELSE 'agent' END, 'availability_status','offline') FROM users u JOIN account_users au ON au.user_id=u.id AND au.account_id=$2 WHERE u.id=$1").bind(a["author_id"].as_i64()).bind(a["account_id"].as_i64()).fetch_optional(db).await?;
    if public {
        let p: Value = sqlx::query_scalar("SELECT to_jsonb(p) FROM portals p WHERE id=$1")
            .bind(a["portal_id"].as_i64())
            .fetch_one(db)
            .await?;
        let pj = public_portal_json(db, &p).await?;
        let mut out = json!({"id":a["id"],"category_id":a["category_id"],"title":a["title"],"content":a["content"],"description":a["description"],"status":status,"position":a["position"],"account_id":a["account_id"],"last_updated_at":a["updated_at"],"slug":a["slug"],"portal":pj,"views":a["views"],"associated_articles":null,"link":format!("hc/{}/articles/{}",p["slug"].as_str().unwrap_or(""),a["slug"].as_str().unwrap_or(""))});
        if !c.is_null() {
            out["category"] = json!({"id":c["id"],"slug":c["slug"],"locale":c["locale"]});
        }
        if let Some(u) = author {
            out["author"] = json!({"name":u["name"],"available_name":u["available_name"],"thumbnail":u["thumbnail"]});
        }
        return Ok(out);
    }
    let root:Option<Value>=sqlx::query_scalar("SELECT jsonb_build_object('id',id,'title',title,'locale',locale) FROM articles WHERE id=$1 AND portal_id=$2").bind(a["associated_article_id"].as_i64()).bind(a["portal_id"].as_i64()).fetch_optional(db).await?;
    let timestamp: i64 = sqlx::query_scalar(
        "SELECT extract(epoch from updated_at)::bigint FROM articles WHERE id=$1",
    )
    .bind(id(a))
    .fetch_one(db)
    .await?;
    let mut out = json!({"id":a["id"],"slug":a["slug"],"title":a["title"],"content":a["content"],"description":a["description"],"status":status,"draft_title":a["draft_title"],"draft_content":a["draft_content"],"position":a["position"],"account_id":a["account_id"],"updated_at":timestamp,"meta":a["meta"],"locale":a["locale"],"associated_article_id":a["associated_article_id"],"root_article":root,"category":{"id":a["category_id"],"name":c["name"],"slug":c["slug"],"locale":c["locale"],"icon":c["icon"],"icon_color":c["icon_color"]},"views":a["views"],"associated_articles":null});
    if let Some(author) = author {
        out["author"] = author;
    }
    Ok(out)
}
async fn public_portal_json(db: &Db, p: &Value) -> Result<Value, ApiError> {
    let rows: Vec<Value> = sqlx::query_scalar(
        "SELECT to_jsonb(c) FROM categories c WHERE portal_id=$1 ORDER BY position",
    )
    .bind(id(p))
    .fetch_all(db)
    .await?;
    let mut categories = Vec::new();
    for c in &rows {
        categories.push(category_json(db, c, None, true).await?);
    }
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM articles WHERE portal_id=$1 AND status=1")
            .bind(id(p))
            .fetch_one(db)
            .await?;
    let config = &p["config"];
    Ok(
        json!({"custom_domain":p["custom_domain"],"header_text":p["header_text"],"homepage_link":p["homepage_link"],"name":p["name"],"page_title":p["page_title"],"slug":p["slug"],"config":{"layout":config["layout"].as_str().unwrap_or("classic"),"social_profiles":config["social_profiles"].as_object().cloned().unwrap_or_default(),"footer_text":config.get("footer_text").cloned().unwrap_or(Value::Null),"footer_columns":config.get("footer_columns").and_then(Value::as_array).cloned().unwrap_or_default()},"categories":if categories.is_empty(){Value::Null}else{json!(categories)},"meta":{"articles_count":count,"categories_count":rows.len(),"default_locale":default_locale(p)}}),
    )
}

async fn portals_index(
    State(st): State<AppState>,
    u: CurrentUser,
    Path(account): Path<i64>,
    Query(q): Query<Params>,
) -> ApiResult {
    require_account(&st.db, &u, account).await?;
    let rows: Vec<Value> =
        sqlx::query_scalar("SELECT to_jsonb(p) FROM portals p WHERE account_id=$1 ORDER BY id")
            .bind(account)
            .fetch_all(&st.db)
            .await?;
    let mut payload = Vec::new();
    for p in &rows {
        payload.push(portal_json(&st.db, p, u.id, false, None).await?);
    }
    Ok(Json(
        json!({"payload":payload,"meta":{"current_page":q.get("page").cloned().unwrap_or("1".into()),"portals_count":rows.len()}}),
    ))
}
async fn portal_show(
    State(st): State<AppState>,
    u: CurrentUser,
    Path((account, slug)): Path<(i64, String)>,
    Query(q): Query<Params>,
) -> ApiResult {
    require_account(&st.db, &u, account).await?;
    let p = portal(&st.db, account, &slug).await?;
    Ok(Json(
        portal_json(&st.db, &p, u.id, true, q.get("locale").map(String::as_str)).await?,
    ))
}
async fn portal_create(
    State(st): State<AppState>,
    u: CurrentUser,
    Path(account): Path<i64>,
    Json(body): Json<Value>,
) -> ApiResult {
    require_account(&st.db, &u, account)
        .await?
        .require_admin()?;
    let b = data(&body, "portal")?;
    let name = text(b, "name").ok_or_else(|| ApiError::bad("Name can't be blank"))?;
    let slug = text(b, "slug")
        .filter(|s| valid_slug(s))
        .ok_or_else(|| ApiError::bad("Slug is invalid"))?;
    let mut cfg = b
        .get("config")
        .filter(|v| v.is_object())
        .cloned()
        .unwrap_or_else(|| json!({"allowed_locales": ["en"]}));
    if let Some(obj) = cfg.as_object_mut()
        && obj.get("layout").is_none_or(|v| v.is_null())
    {
        obj.insert("layout".into(), json!("documentation"));
    }
    validate_portal_footer_config(&cfg)?;
    let p:Value=sqlx::query_scalar("INSERT INTO portals (account_id,name,slug,color,custom_domain,homepage_link,page_title,header_text,config,created_at,updated_at) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,now(),now()) RETURNING to_jsonb(portals.*)").bind(account).bind(name).bind(slug).bind(text(b,"color")).bind(text(b,"custom_domain")).bind(text(b,"homepage_link")).bind(text(b,"page_title")).bind(text(b,"header_text")).bind(cfg).fetch_one(&st.db).await?;
    if let Some(signed) = b
        .get("blob_id")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        && let Some((blob_id, _, _)) =
            crate::storage::find_account_blob(&st.db, account, signed).await?
    {
        let _ = crate::storage::swap_attachment(&st.db, "Portal", id(&p), "logo", Some(blob_id))
            .await?;
    }
    Ok(Json(portal_json(&st.db, &p, u.id, false, None).await?))
}
// Only static, allowlisted identifiers enter these statements; values remain bound JSON.
async fn update(
    db: &Db,
    table: &str,
    pid: i64,
    row_id: i64,
    b: &Value,
    fields: &[&str],
    touch: bool,
) -> Result<Value, ApiError> {
    let mut set = Vec::new();
    for field in fields {
        if b.get(*field).is_some() {
            set.push(format!(
                "{field}=(jsonb_populate_record(NULL::{table}, $1)).{field}"
            ));
        }
    }
    if touch {
        set.push("updated_at=now()".into());
    }
    if set.is_empty() {
        return Ok(sqlx::query_scalar(&format!(
            "SELECT to_jsonb(t) FROM {table} t WHERE id=$2 AND {}=$3",
            if table == "portals" {
                "account_id"
            } else {
                "portal_id"
            }
        ))
        .bind(b)
        .bind(row_id)
        .bind(pid)
        .fetch_one(db)
        .await?);
    }
    let sql = format!(
        "UPDATE {table} SET {} WHERE id=$2 AND {}=$3 RETURNING to_jsonb({table}.*)",
        set.join(","),
        if table == "portals" {
            "account_id"
        } else {
            "portal_id"
        }
    );
    Ok(sqlx::query_scalar(&sql)
        .bind(b)
        .bind(row_id)
        .bind(pid)
        .fetch_one(db)
        .await?)
}
const PORTAL_FIELDS: &[&str] = &[
    "name",
    "slug",
    "color",
    "custom_domain",
    "header_text",
    "homepage_link",
    "page_title",
    "archived",
    "config",
    "password_digest",
];
const CATEGORY_FIELDS: &[&str] = &[
    "name",
    "description",
    "position",
    "slug",
    "locale",
    "icon",
    "icon_color",
    "parent_category_id",
    "associated_category_id",
];
const ARTICLE_FIELDS: &[&str] = &[
    "title",
    "slug",
    "position",
    "content",
    "description",
    "category_id",
    "author_id",
    "associated_article_id",
    "status",
    "locale",
    "draft_title",
    "draft_content",
    "meta",
];
async fn portal_update(
    State(st): State<AppState>,
    u: CurrentUser,
    Path((account, slug)): Path<(i64, String)>,
    Json(body): Json<Value>,
) -> ApiResult {
    require_account(&st.db, &u, account)
        .await?
        .require_admin()?;
    let p = portal(&st.db, account, &slug).await?;
    let mut b = data(&body, "portal")?.clone();
    if let Some(s) = b.get("slug") {
        if !s.as_str().is_some_and(valid_slug) {
            return Err(ApiError::bad("Slug is invalid"));
        }
    }
    if let Some(cfg) = b.get_mut("config") {
        if let (Some(old), Some(new)) = (p["config"].as_object(), cfg.as_object_mut()) {
            for (k, v) in old {
                new.entry(k.clone()).or_insert(v.clone());
            }
        }
        validate_portal_footer_config(cfg)?;
        validate_portal_visibility(cfg)?;
    }
    let effective_visibility = b
        .get("config")
        .and_then(|c| c["visibility"].as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| portal_visibility(&p))
        .to_string();
    let raw_password = b
        .get("password")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if effective_visibility == "private_with_password" {
        let linked_inboxes: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM inboxes WHERE portal_id=$1::bigint)")
                .bind(id(&p))
                .fetch_one(&st.db)
                .await?;
        if linked_inboxes {
            return Err(ApiError(
                StatusCode::UNPROCESSABLE_ENTITY,
                "Remove this help center from its inboxes before password protecting it".into(),
            ));
        }
        if let Some(pw) = raw_password {
            let digest = crate::auth::hash_password_async(pw).await?;
            b["password_digest"] = json!(digest);
        } else if portal_password_salt(&p).is_none() {
            return Err(ApiError(
                StatusCode::UNPROCESSABLE_ENTITY,
                "Password can't be blank".into(),
            ));
        }
    } else if p["password_digest"].as_str().is_some_and(|s| !s.is_empty()) {
        b["password_digest"] = Value::Null;
    }
    let p = update(&st.db, "portals", account, id(&p), &b, PORTAL_FIELDS, true).await?;
    if let Some(signed) = b
        .get("blob_id")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        && let Some((blob_id, _, _)) =
            crate::storage::find_account_blob(&st.db, account, signed).await?
    {
        let _ = crate::storage::swap_attachment(&st.db, "Portal", id(&p), "logo", Some(blob_id))
            .await?;
    }
    Ok(Json(portal_json(&st.db, &p, u.id, false, None).await?))
}
async fn portal_archive(
    State(st): State<AppState>,
    u: CurrentUser,
    Path((account, slug)): Path<(i64, String)>,
) -> ApiResult {
    require_account(&st.db, &u, account)
        .await?
        .require_admin()?;
    let p = portal(&st.db, account, &slug).await?;
    update(
        &st.db,
        "portals",
        account,
        id(&p),
        &json!({"archived":true}),
        PORTAL_FIELDS,
        true,
    )
    .await?;
    Ok(Json(json!({})))
}
async fn portal_delete(
    State(st): State<AppState>,
    u: CurrentUser,
    Path((account, slug)): Path<(i64, String)>,
) -> ApiResult {
    require_account(&st.db, &u, account)
        .await?
        .require_admin()?;
    let p = portal(&st.db, account, &slug).await?;
    let mut tx = st.db.begin().await?;
    let pid = id(&p);
    sqlx::query("DELETE FROM related_categories WHERE category_id IN (SELECT id FROM categories WHERE portal_id=$1) OR related_category_id IN (SELECT id FROM categories WHERE portal_id=$1)").bind(pid).execute(&mut *tx).await?;
    sqlx::query("DELETE FROM article_versions WHERE article_id IN (SELECT id FROM articles WHERE portal_id=$1)")
        .bind(pid)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM articles WHERE portal_id=$1")
        .bind(pid)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM categories WHERE portal_id=$1")
        .bind(pid)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM portals_members WHERE portal_id=$1")
        .bind(pid)
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE inboxes SET portal_id=NULL WHERE portal_id=$1")
        .bind(pid)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM portals WHERE id=$1 AND account_id=$2")
        .bind(pid)
        .bind(account)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Json(json!({})))
}
async fn portal_logo_delete(
    State(st): State<AppState>,
    u: CurrentUser,
    Path((account, slug)): Path<(i64, String)>,
    Query(q): Query<Params>,
) -> ApiResult {
    require_account(&st.db, &u, account)
        .await?
        .require_admin()?;
    let p = portal(&st.db, account, &slug).await?;
    let dark = matches!(
        q.get("dark").map(String::as_str),
        Some("true" | "1" | "t" | "yes")
    );
    let name = if dark { "dark_logo" } else { "logo" };
    let old: Vec<i64> = sqlx::query_scalar(
        "DELETE FROM active_storage_attachments WHERE record_type='Portal' AND record_id=$1 AND name=$2 RETURNING blob_id",
    )
    .bind(id(&p))
    .bind(name)
    .fetch_all(&st.db)
    .await?;
    if !old.is_empty() {
        sqlx::query(
            "DELETE FROM active_storage_blobs b WHERE b.id = ANY($1) AND NOT EXISTS (SELECT 1 FROM active_storage_attachments a WHERE a.blob_id = b.id)",
        )
        .bind(&old)
        .execute(&st.db)
        .await?;
    }
    Ok(Json(json!({})))
}
async fn portal_remove_locale(
    State(st): State<AppState>,
    u: CurrentUser,
    Path((account, slug)): Path<(i64, String)>,
    Query(q): Query<Params>,
    body: Option<Json<Value>>,
) -> ApiResult {
    require_account(&st.db, &u, account)
        .await?
        .require_admin()?;
    let p = portal(&st.db, account, &slug).await?;
    let locale = q
        .get("locale")
        .map(|s| s.trim().to_string())
        .or_else(|| {
            body.as_ref()
                .and_then(|Json(v)| v["locale"].as_str().map(|s| s.trim().to_string()))
        })
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::bad("locale is required"))?;
    if locale == default_locale(&p) {
        return Err(ApiError::bad("Cannot remove the default locale"));
    }
    let pid = id(&p);
    let mut cfg = p["config"].clone();
    if let Some(arr) = cfg.get_mut("allowed_locales").and_then(Value::as_array_mut) {
        arr.retain(|v| v.as_str() != Some(locale.as_str()));
    }
    if let Some(arr) = cfg.get_mut("draft_locales").and_then(Value::as_array_mut) {
        arr.retain(|v| v.as_str() != Some(locale.as_str()));
    }
    let mut tx = st.db.begin().await?;
    sqlx::query("DELETE FROM article_versions WHERE article_id IN (SELECT id FROM articles WHERE portal_id=$1 AND locale=$2 AND account_id=$3)")
        .bind(pid)
        .bind(&locale)
        .bind(account)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM articles WHERE portal_id=$1 AND locale=$2 AND account_id=$3")
        .bind(pid)
        .bind(&locale)
        .bind(account)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM categories WHERE portal_id=$1 AND locale=$2 AND account_id=$3")
        .bind(pid)
        .bind(&locale)
        .bind(account)
        .execute(&mut *tx)
        .await?;
    let updated: Value = sqlx::query_scalar(
        "UPDATE portals SET config=$3, updated_at=now() WHERE id=$1 AND account_id=$2 RETURNING to_jsonb(portals)",
    )
    .bind(pid)
    .bind(account)
    .bind(cfg)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Json(
        portal_json(&st.db, &updated, u.id, false, None).await?,
    ))
}
fn valid_email(s: &str) -> bool {
    let s = s.trim();
    let Some((local, domain)) = s.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && !domain.is_empty()
        && domain.contains('.')
        && !s.contains(char::is_whitespace)
        && !domain.starts_with('.')
        && !domain.ends_with('.')
}
async fn portal_send_instructions(
    State(st): State<AppState>,
    u: CurrentUser,
    Path((account, slug)): Path<(i64, String)>,
    Json(body): Json<Value>,
) -> ApiResult {
    require_account(&st.db, &u, account)
        .await?
        .require_admin()?;
    let p = portal(&st.db, account, &slug).await?;
    let email = text(&body, "email")
        .map(str::trim)
        .ok_or_else(|| ApiError::bad("Email is required"))?;
    if !valid_email(email) {
        return Err(ApiError::bad("Invalid email format"));
    }
    let custom_domain = text(&p, "custom_domain")
        .map(str::trim)
        .ok_or_else(|| ApiError::bad("Custom domain is not configured"))?;
    let raw_target = std::env::var("HELPCENTER_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::env::var("FRONTEND_URL")
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or_else(|| st.frontend_url.clone());
    let target_host = raw_target
        .trim()
        .strip_prefix("https://")
        .or_else(|| raw_target.trim().strip_prefix("http://"))
        .unwrap_or(raw_target.trim())
        .split('/')
        .next()
        .unwrap_or("localhost");
    let cname_record = format!("{custom_domain} CNAME {target_host}");
    let subject = format!("Finish setting up {custom_domain}");
    let html = format!(
        "<p>Add the following CNAME record to your DNS provider to finish setting up <strong>{custom_domain}</strong>:</p><pre>{cname_record}</pre>"
    );
    tracing::info!(
        to = email,
        custom_domain,
        cname_record,
        "portal CNAME instructions"
    );
    if let Err(e) = crate::mailer::send_html(email, &subject, html).await {
        tracing::warn!(to = email, error = %e, "failed to send portal CNAME instructions");
    }
    Ok(Json(json!({ "message": "Instructions sent successfully" })))
}
async fn portal_ssl_status(
    State(st): State<AppState>,
    u: CurrentUser,
    Path((account, slug)): Path<(i64, String)>,
) -> ApiResult {
    require_account(&st.db, &u, account).await?;
    let p = portal(&st.db, account, &slug).await?;
    if text(&p, "custom_domain").is_none() {
        return Err(ApiError::bad("Custom domain is not configured"));
    }
    let ssl = &p["ssl_settings"];
    Ok(Json(json!({
        "status": ssl.get("cf_status").cloned().unwrap_or(Value::Null),
        "verification_errors": ssl.get("cf_verification_errors").cloned().unwrap_or(Value::Null),
    })))
}
async fn categories_index(
    State(st): State<AppState>,
    u: CurrentUser,
    Path((account, slug)): Path<(i64, String)>,
    Query(q): Query<Params>,
) -> ApiResult {
    require_account(&st.db, &u, account).await?;
    let p = portal(&st.db, account, &slug).await?;
    let loc = q.get("locale").map(String::as_str);
    let rows:Vec<Value>=sqlx::query_scalar("SELECT to_jsonb(c) FROM categories c WHERE portal_id=$1 AND ($2::text IS NULL OR locale=$2) ORDER BY position LIMIT 1000 OFFSET $3").bind(id(&p)).bind(loc).bind((page(&q)-1)*1000).fetch_all(&st.db).await?;
    let mut payload = Vec::new();
    for c in &rows {
        payload.push(category_json(&st.db, c, loc, false).await?);
    }
    Ok(Json(
        json!({"payload":payload,"meta":{"current_page":q.get("page").cloned().unwrap_or("1".into()),"categories_count":rows.len()}}),
    ))
}
async fn category_create(
    State(st): State<AppState>,
    u: CurrentUser,
    Path((account, slug)): Path<(i64, String)>,
    Json(body): Json<Value>,
) -> ApiResult {
    require_account(&st.db, &u, account)
        .await?
        .require_admin()?;
    let p = portal(&st.db, account, &slug).await?;
    let b = data(&body, "category")?;
    let name = text(b, "name").ok_or_else(|| ApiError::bad("Name can't be blank"))?;
    let s = text(b, "slug").ok_or_else(|| ApiError::bad("Slug can't be blank"))?;
    let locale = text(b, "locale").unwrap_or("en");
    validate_locale(&p, locale)?;
    validate_category_refs(&st.db, &p, b, None, CATEGORY_LINK_FIELDS).await?;
    let c:Value=sqlx::query_scalar("INSERT INTO categories (account_id,portal_id,name,slug,description,locale,position,icon,icon_color,created_at,updated_at) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,now(),now()) RETURNING to_jsonb(categories.*)").bind(account).bind(id(&p)).bind(name).bind(s).bind(text(b,"description")).bind(locale).bind(b["position"].as_i64().map(|x|x as i32)).bind(text(b,"icon").unwrap_or("")).bind(text(b,"icon_color").unwrap_or("")).fetch_one(&st.db).await?;
    let c = update_category_extras(&st.db, &p, &c, b).await?;
    Ok(Json(
        json!({"payload":category_json(&st.db,&c,None,false).await?}),
    ))
}
fn validate_locale(p: &Value, locale: &str) -> Result<(), ApiError> {
    let ok = p["config"]["allowed_locales"]
        .as_array()
        .map(|a| a.contains(&json!(locale)))
        .unwrap_or(locale == "en");
    if ok {
        Ok(())
    } else {
        Err(ApiError::bad(
            "Locale is not part of portal's allowed locales",
        ))
    }
}
const CATEGORY_LINK_FIELDS: &[&str] = &["parent_category_id", "associated_category_id"];

async fn validate_category_refs(
    db: &Db,
    portal: &Value,
    b: &Value,
    old: Option<&Value>,
    fields: &[&str],
) -> Result<(), ApiError> {
    for k in fields {
        let Some(value) = b.get(*k) else { continue };
        if value.is_null() || old.is_some_and(|o| o[*k] == *value) {
            continue;
        }
        let invalid = || ApiError(StatusCode::UNPROCESSABLE_ENTITY, format!("{k} is invalid"));
        let v = value.as_i64().ok_or_else(invalid)?;
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM categories WHERE id=$1 AND portal_id=$2 AND account_id=$3)",
        )
        .bind(v)
        .bind(id(portal))
        .bind(portal["account_id"].as_i64())
        .fetch_one(db)
        .await?;
        if !exists {
            return Err(invalid());
        }
    }
    Ok(())
}
async fn update_category_extras(
    db: &Db,
    p: &Value,
    c: &Value,
    b: &Value,
) -> Result<Value, ApiError> {
    let c = update(db, "categories", id(p), id(c), b, CATEGORY_FIELDS, true).await?;
    if let Some(ids) = b["related_category_ids"].as_array() {
        if !ids.is_empty() {
            let mut tx = db.begin().await?;
            sqlx::query("DELETE FROM related_categories WHERE category_id=$1")
                .bind(id(&c))
                .execute(&mut *tx)
                .await?;
            for related in ids {
                let rid = related
                    .as_i64()
                    .ok_or_else(|| ApiError::bad("Invalid category"))?;
                sqlx::query("INSERT INTO related_categories(category_id,related_category_id,created_at,updated_at) SELECT $1,id,now(),now() FROM categories WHERE id=$2 AND portal_id=$3 ON CONFLICT DO NOTHING").bind(id(&c)).bind(rid).bind(id(p)).execute(&mut *tx).await?;
            }
            tx.commit().await?;
        }
    }
    Ok(c)
}
async fn category_show(
    State(st): State<AppState>,
    u: CurrentUser,
    Path((account, slug, cid)): Path<(i64, String, i64)>,
) -> ApiResult {
    require_account(&st.db, &u, account)
        .await?
        .require_admin()?;
    let p = portal(&st.db, account, &slug).await?;
    let c: Value =
        sqlx::query_scalar("SELECT to_jsonb(c) FROM categories c WHERE id=$1 AND portal_id=$2")
            .bind(cid)
            .bind(id(&p))
            .fetch_one(&st.db)
            .await?;
    Ok(Json(
        json!({"payload":category_json(&st.db,&c,None,false).await?}),
    ))
}
async fn category_update(
    State(st): State<AppState>,
    u: CurrentUser,
    Path((account, slug, cid)): Path<(i64, String, i64)>,
    Json(body): Json<Value>,
) -> ApiResult {
    require_account(&st.db, &u, account)
        .await?
        .require_admin()?;
    let p = portal(&st.db, account, &slug).await?;
    let b = data(&body, "category")?;
    if let Some(l) = text(b, "locale") {
        validate_locale(&p, l)?;
    }
    let c: Value =
        sqlx::query_scalar("SELECT to_jsonb(c) FROM categories c WHERE id=$1 AND portal_id=$2")
            .bind(cid)
            .bind(id(&p))
            .fetch_one(&st.db)
            .await?;
    validate_category_refs(&st.db, &p, b, Some(&c), CATEGORY_LINK_FIELDS).await?;
    let c = update_category_extras(&st.db, &p, &c, b).await?;
    Ok(Json(
        json!({"payload":category_json(&st.db,&c,None,false).await?}),
    ))
}
async fn category_delete(
    State(st): State<AppState>,
    u: CurrentUser,
    Path((account, slug, cid)): Path<(i64, String, i64)>,
) -> ApiResult {
    require_account(&st.db, &u, account)
        .await?
        .require_admin()?;
    let p = portal(&st.db, account, &slug).await?;
    let mut tx = st.db.begin().await?;
    let found: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM categories WHERE id=$1 AND portal_id=$2)")
            .bind(cid)
            .bind(id(&p))
            .fetch_one(&mut *tx)
            .await?;
    if !found {
        return Err(ApiError::not_found());
    }
    sqlx::query("UPDATE articles SET category_id=NULL WHERE category_id=$1 AND portal_id=$2")
        .bind(cid)
        .bind(id(&p))
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE categories SET parent_category_id=NULL WHERE parent_category_id=$1 AND portal_id=$2").bind(cid).bind(id(&p)).execute(&mut *tx).await?;
    sqlx::query("UPDATE categories SET associated_category_id=NULL WHERE associated_category_id=$1 AND portal_id=$2").bind(cid).bind(id(&p)).execute(&mut *tx).await?;
    sqlx::query("DELETE FROM related_categories WHERE category_id=$1 OR related_category_id=$1")
        .bind(cid)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM categories WHERE id=$1 AND portal_id=$2")
        .bind(cid)
        .bind(id(&p))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Json(json!({})))
}
async fn reorder(db: &Db, pid: i64, table: &str, body: &Value) -> Result<Value, ApiError> {
    let mut tx = db.begin().await?;
    let mut positions = serde_json::Map::new();
    if let Some(m) = body["positions_hash"].as_object() {
        for (key, val) in m {
            let row: i64 = key.parse().map_err(|_| ApiError::bad("Invalid id"))?;
            let pos = val
                .as_i64()
                .or_else(|| val.as_str().and_then(|s| s.parse().ok()))
                .filter(|n| i32::try_from(*n).is_ok())
                .ok_or_else(|| ApiError::bad("Invalid position"))?;
            let sql = format!(
                "UPDATE {table} SET position=$1,updated_at=now() WHERE id=$2 AND portal_id=$3"
            );
            let result = sqlx::query(&sql)
                .bind(pos as i32)
                .bind(row)
                .bind(pid)
                .execute(&mut *tx)
                .await?;
            if result.rows_affected() == 0 {
                return Err(ApiError::not_found());
            }
            positions.insert(key.clone(), json!(pos));
        }
    }
    tx.commit().await?;
    Ok(json!(positions))
}
async fn category_reorder(
    State(st): State<AppState>,
    u: CurrentUser,
    Path((account, slug)): Path<(i64, String)>,
    Json(body): Json<Value>,
) -> ApiResult {
    require_account(&st.db, &u, account)
        .await?
        .require_admin()?;
    let p = portal(&st.db, account, &slug).await?;
    reorder(&st.db, id(&p), "categories", &body).await?;
    Ok(Json(json!({})))
}
async fn article_reorder(
    State(st): State<AppState>,
    u: CurrentUser,
    Path((account, slug)): Path<(i64, String)>,
    Json(body): Json<Value>,
) -> ApiResult {
    require_account(&st.db, &u, account)
        .await?
        .require_admin()?;
    let p = portal(&st.db, account, &slug).await?;
    Ok(Json(
        json!({"positions":reorder(&st.db,id(&p),"articles",&body).await?}),
    ))
}

async fn articles_index(
    State(st): State<AppState>,
    u: CurrentUser,
    Path((account, slug)): Path<(i64, String)>,
    Query(q): Query<Params>,
) -> ApiResult {
    require_account(&st.db, &u, account).await?;
    let p = portal(&st.db, account, &slug).await?;
    let locale = q.get("locale").filter(|s| !s.is_empty());
    let category = q.get("category_slug").filter(|s| !s.is_empty());
    let query = q.get("query").filter(|s| !s.is_empty());
    let author = q.get("author_id").and_then(|s| s.parse::<i64>().ok());
    let status = q.get("status").map(|s| status_number(s)).transpose()?;
    let rows:Vec<Value>=sqlx::query_scalar("SELECT to_jsonb(a) FROM articles a LEFT JOIN categories c ON c.id=a.category_id WHERE a.portal_id=$1 AND ($2::text IS NULL OR a.locale=$2) AND ($3::text IS NULL OR c.slug=$3) AND ($4::text IS NULL OR (a.title ILIKE '%'||$4||'%' OR a.description ILIKE '%'||$4||'%' OR a.content ILIKE '%'||$4||'%')) AND ($5::bigint IS NULL OR a.author_id=$5) ORDER BY CASE WHEN $3::text IS NOT NULL THEN a.position END ASC, a.updated_at DESC").bind(id(&p)).bind(locale).bind(category).bind(query).bind(author).fetch_all(&st.db).await?;
    let all: i64 = sqlx::query_scalar("SELECT count(*) FROM articles WHERE portal_id=$1")
        .bind(id(&p))
        .fetch_one(&st.db)
        .await?;
    let mut payload = Vec::new();
    for a in rows
        .iter()
        .filter(|a| status.is_none_or(|s| a["status"].as_i64() == Some(s as i64)))
        .skip(((page(&q) - 1) * 25) as usize)
        .take(25)
    {
        payload.push(article_json(&st.db, a, false).await?);
    }
    let count = |n: i64| {
        rows.iter()
            .filter(|a| a["status"].as_i64() == Some(n))
            .count()
    };
    let mine = rows
        .iter()
        .filter(|a| a["author_id"].as_i64() == Some(u.id))
        .count();
    Ok(Json(
        json!({"payload":payload,"meta":{"all_articles_count":all,"archived_articles_count":count(2),"articles_count":rows.len(),"current_page":q.get("page").cloned().unwrap_or("1".into()),"draft_articles_count":count(0),"mine_articles_count":mine,"published_count":count(1)}}),
    ))
}
fn status_number(s: &str) -> Result<i32, ApiError> {
    match s.trim() {
        "0" | "draft" => Ok(0),
        "1" | "published" => Ok(1),
        "2" | "archived" => Ok(2),
        _ => Err(ApiError::bad("Invalid status")),
    }
}
async fn validate_article(
    db: &Db,
    p: &Value,
    b: &Value,
    old: Option<&Value>,
    account: i64,
) -> Result<Value, ApiError> {
    let mut value = old.cloned().unwrap_or(json!({}));
    let o = value
        .as_object_mut()
        .ok_or_else(|| ApiError::bad("Invalid article"))?;
    for (k, v) in b
        .as_object()
        .ok_or_else(|| ApiError::bad("Invalid article"))?
    {
        if ARTICLE_FIELDS.contains(&k.as_str()) {
            o.insert(k.clone(), v.clone());
        }
    }
    if let Some(s) = value["status"].as_str() {
        value["status"] = json!(status_number(s)?);
    } else if value["status"].is_null() {
        value["status"] = json!(0);
    } else if ![0, 1, 2].contains(&value["status"].as_i64().unwrap_or(-1)) {
        return Err(ApiError::bad("Invalid status"));
    }
    if text(&value, "title").is_none() {
        return Err(ApiError::bad("Title can't be blank"));
    }
    if value["status"] == 1 && text(&value, "content").is_none() {
        return Err(ApiError::bad("Content can't be blank"));
    }
    for field in ["content", "draft_content"] {
        if let Some(s) = value[field].as_str()
            && s.chars().count() > 50_000
        {
            return Err(ApiError(
                StatusCode::UNPROCESSABLE_ENTITY,
                "Content is too long (maximum is 50000 characters)".into(),
            ));
        }
    }
    if let Some(s) = text(&value, "slug") {
        if !valid_slug(s) {
            return Err(ApiError::bad("Slug is invalid"));
        }
    } else {
        value["slug"] = json!(uuid::Uuid::new_v4().simple().to_string());
    }
    let author = value["author_id"]
        .as_i64()
        .ok_or_else(|| ApiError::bad("Author can't be blank"))?;
    let ok: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM account_users WHERE account_id=$1 AND user_id=$2)",
    )
    .bind(account)
    .bind(author)
    .fetch_one(db)
    .await?;
    if !ok {
        return Err(ApiError::bad("Invalid author ID"));
    }
    validate_category_refs(db, p, &value, old, &["category_id"]).await?;
    if let Some(cid) = value["category_id"].as_i64() {
        let locale: Option<String> =
            sqlx::query_scalar("SELECT locale FROM categories WHERE id=$1 AND portal_id=$2")
                .bind(cid)
                .bind(id(p))
                .fetch_optional(db)
                .await?;
        value["locale"] = json!(locale.as_deref().unwrap_or_else(|| default_locale(p)));
    } else if text(&value, "locale").is_none() {
        value["locale"] = json!(default_locale(p));
    }
    if let Some(root) = value["associated_article_id"].as_i64() {
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM articles WHERE id=$1 AND portal_id=$2)",
        )
        .bind(root)
        .bind(id(p))
        .fetch_one(db)
        .await?;
        if !exists {
            return Err(ApiError::bad("Invalid associated article"));
        }
    }
    if !value["meta"]["noindex"].is_null() && !value["meta"]["noindex"].is_boolean() {
        return Err(ApiError::bad("Invalid noindex"));
    }
    Ok(value)
}
async fn article_webhook_data(
    db: &Db,
    account_id: i64,
    p: &Value,
    a: &Value,
) -> Result<Value, ApiError> {
    let acc_name: String = sqlx::query_scalar("SELECT name FROM accounts WHERE id = $1")
        .bind(account_id)
        .fetch_optional(db)
        .await?
        .unwrap_or_default();
    let author: Option<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('id', id, 'name', name, 'email', email) FROM users WHERE id = $1",
    )
    .bind(a["author_id"].as_i64())
    .fetch_optional(db)
    .await?;
    let category: Option<Value> = if let Some(cid) = a["category_id"].as_i64() {
        sqlx::query_scalar(
            "SELECT jsonb_build_object('id', id, 'name', name, 'slug', slug, 'locale', locale) FROM categories WHERE id = $1 AND account_id = $2",
        )
        .bind(cid)
        .bind(account_id)
        .fetch_optional(db)
        .await?
    } else {
        None
    };
    let status = match a["status"].as_i64() {
        Some(1) => "published",
        Some(2) => "archived",
        _ => "draft",
    };
    Ok(json!({
        "account": { "id": account_id, "name": acc_name },
        "author": author,
        "category": category,
        "content": a["content"],
        "created_at": a["created_at"],
        "description": a["description"],
        "id": a["id"],
        "locale": a["locale"],
        "meta": a["meta"],
        "portal": {
            "id": p["id"],
            "name": p["name"],
            "slug": p["slug"],
            "custom_domain": p["custom_domain"],
        },
        "position": a["position"],
        "slug": a["slug"],
        "status": status,
        "title": a["title"],
        "updated_at": a["updated_at"],
        "views": a["views"],
    }))
}

async fn article_create(
    State(st): State<AppState>,
    u: CurrentUser,
    Path((account, slug)): Path<(i64, String)>,
    Json(body): Json<Value>,
) -> ApiResult {
    require_account(&st.db, &u, account)
        .await?
        .require_admin()?;
    let p = portal(&st.db, account, &slug).await?;
    let b = validate_article(&st.db, &p, data(&body, "article")?, None, account).await?;
    let a:Value=sqlx::query_scalar("INSERT INTO articles (account_id,portal_id,title,slug,content,description,status,category_id,author_id,locale,position,views,meta,draft_title,draft_content,associated_article_id,created_at,updated_at) SELECT $2,$3,x.title,x.slug,x.content,x.description,x.status,x.category_id,x.author_id,x.locale,COALESCE(x.position,(SELECT COALESCE(max(position),0)+10 FROM articles WHERE account_id=$2 AND category_id IS NOT DISTINCT FROM x.category_id)),0,COALESCE(x.meta,'{}'::jsonb),x.draft_title,x.draft_content,x.associated_article_id,now(),now() FROM jsonb_populate_record(NULL::articles,$1) x RETURNING to_jsonb(articles.*)").bind(&b).bind(account).bind(id(&p)).fetch_one(&st.db).await?;
    if a["status"].as_i64() == Some(1) {
        let mut conn = st.db.acquire().await?;
        record_article_version(
            &mut conn,
            account,
            Some(u.id),
            id(&a),
            0,
            None,
            None,
            None,
            1,
            a["title"].as_str().map(str::to_owned),
            a["content"].as_str().map(str::to_owned),
        )
        .await?;
    }
    if let Ok(wh) = article_webhook_data(&st.db, account, &p, &a).await {
        crate::events::publish("article.created", account, wh, None);
    }
    Ok(Json(
        json!({"payload":article_json(&st.db,&a,false).await?}),
    ))
}
async fn article_row(db: &Db, pid: i64, aid: i64) -> Result<Value, ApiError> {
    Ok(
        sqlx::query_scalar("SELECT to_jsonb(a) FROM articles a WHERE id=$1 AND portal_id=$2")
            .bind(aid)
            .bind(pid)
            .fetch_one(db)
            .await?,
    )
}
async fn article_show(
    State(st): State<AppState>,
    u: CurrentUser,
    Path((account, slug, aid)): Path<(i64, String, i64)>,
) -> ApiResult {
    require_account(&st.db, &u, account)
        .await?
        .require_admin()?;
    let p = portal(&st.db, account, &slug).await?;
    let a = article_row(&st.db, id(&p), aid).await?;
    Ok(Json(
        json!({"payload":article_json(&st.db,&a,false).await?}),
    ))
}
async fn article_preview_token(
    State(st): State<AppState>,
    u: CurrentUser,
    Path((account, slug, aid)): Path<(i64, String, i64)>,
) -> ApiResult {
    require_account(&st.db, &u, account).await?;
    let p = portal(&st.db, account, &slug).await?;
    let _ = article_row(&st.db, id(&p), aid).await?;
    let preview_token = crate::common::sign_oauth_claims(
        "article_preview",
        &json!({
            "purpose": "article_preview",
            "article_id": aid,
            "portal_id": id(&p),
            "exp": chrono::Utc::now().timestamp() + 3600,
        }),
    );
    Ok(Json(json!({ "preview_token": preview_token })))
}
async fn article_update(
    State(st): State<AppState>,
    u: CurrentUser,
    Path((account, slug, aid)): Path<(i64, String, i64)>,
    Json(body): Json<Value>,
) -> ApiResult {
    require_account(&st.db, &u, account)
        .await?
        .require_admin()?;
    let p = portal(&st.db, account, &slug).await?;
    let old = article_row(&st.db, id(&p), aid).await?;
    let mut input = data(&body, "article")?.clone();
    if let Some(author) = input["author_id"].as_i64() {
        let ok: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM account_users WHERE account_id=$1 AND user_id=$2)",
        )
        .bind(account)
        .bind(author)
        .fetch_one(&st.db)
        .await?;
        if !ok {
            input.as_object_mut().unwrap().remove("author_id");
        }
    }
    let b = validate_article(&st.db, &p, &input, Some(&old), account).await?;
    let touch = input
        .as_object()
        .unwrap()
        .keys()
        .any(|k| k != "draft_title" && k != "draft_content");
    let a = update(&st.db, "articles", id(&p), aid, &b, ARTICLE_FIELDS, touch).await?;
    {
        let mut conn = st.db.acquire().await?;
        let old_ts = old["updated_at"]
            .as_str()
            .and_then(|s| chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f").ok());
        record_article_version(
            &mut conn,
            account,
            Some(u.id),
            aid,
            old["status"].as_i64().unwrap_or(0) as i32,
            old["title"].as_str().map(str::to_owned),
            old["content"].as_str().map(str::to_owned),
            old_ts,
            a["status"].as_i64().unwrap_or(0) as i32,
            a["title"].as_str().map(str::to_owned),
            a["content"].as_str().map(str::to_owned),
        )
        .await?;
    }
    let mut changed = serde_json::Map::new();
    for k in [
        "title",
        "slug",
        "content",
        "description",
        "status",
        "category_id",
        "author_id",
        "locale",
        "meta",
        "associated_article_id",
    ] {
        if old.get(k) != a.get(k) {
            changed.insert(k.to_string(), json!([old.get(k), a.get(k)]));
        }
    }
    if !changed.is_empty()
        && let Ok(wh) = article_webhook_data(&st.db, account, &p, &a).await
    {
        crate::events::publish("article.updated", account, wh, Some(Value::Object(changed)));
    }
    Ok(Json(
        json!({"payload":article_json(&st.db,&a,false).await?}),
    ))
}
async fn article_delete(
    State(st): State<AppState>,
    u: CurrentUser,
    Path((account, slug, aid)): Path<(i64, String, i64)>,
) -> ApiResult {
    require_account(&st.db, &u, account)
        .await?
        .require_admin()?;
    let p = portal(&st.db, account, &slug).await?;
    let old = article_row(&st.db, id(&p), aid).await.ok();
    let mut tx = st.db.begin().await?;
    sqlx::query("DELETE FROM article_versions WHERE article_id=$1 AND account_id=$2")
        .bind(aid)
        .bind(account)
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE articles SET associated_article_id=NULL WHERE associated_article_id=$1 AND portal_id=$2").bind(aid).bind(id(&p)).execute(&mut *tx).await?;
    let n = sqlx::query("DELETE FROM articles WHERE id=$1 AND portal_id=$2")
        .bind(aid)
        .bind(id(&p))
        .execute(&mut *tx)
        .await?
        .rows_affected();
    if n == 0 {
        return Err(ApiError::not_found());
    }
    tx.commit().await?;
    if let Some(a) = old
        && let Ok(wh) = article_webhook_data(&st.db, account, &p, &a).await
    {
        crate::events::publish("article.deleted", account, wh, None);
    }
    Ok(Json(json!({})))
}
fn article_ids(body: &Value) -> Vec<i64> {
    body.get("ids")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| {
                    v.as_i64()
                        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
                })
                .collect()
        })
        .unwrap_or_default()
}
fn is_select_all(body: &Value) -> bool {
    match body.get("select_all") {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => matches!(s.trim().to_ascii_lowercase().as_str(), "true" | "1"),
        Some(Value::Number(n)) => n.as_i64() == Some(1),
        _ => false,
    }
}

async fn resolve_bulk_article_ids(
    db: &Db,
    portal_id: i64,
    body: &Value,
) -> Result<(bool, Vec<i64>), ApiError> {
    if !is_select_all(body) {
        let ids = article_ids(body);
        let matched: Vec<i64> = if ids.is_empty() {
            Vec::new()
        } else {
            sqlx::query_scalar("SELECT id FROM articles WHERE portal_id=$1 AND id = ANY($2)")
                .bind(portal_id)
                .bind(&ids)
                .fetch_all(db)
                .await?
        };
        return Ok((false, matched));
    }

    let filters = body.get("filters").and_then(Value::as_object);
    let f_str = |k: &str| {
        filters
            .and_then(|m| m.get(k))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let locale = f_str("locale");
    let category_slug = f_str("category_slug");
    let query = f_str("query");
    let author_id = filters.and_then(|m| m.get("author_id")).and_then(|v| {
        v.as_i64()
            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
    });
    let status_filter = match filters.and_then(|m| m.get("status")) {
        None | Some(Value::Null) => None,
        Some(Value::Number(n)) => n.as_i64().map(|x| x as i32),
        Some(Value::String(s)) if s.trim().is_empty() => None,
        Some(Value::String(s)) => Some(status_number(s)?),
        Some(_) => None,
    };

    let matched: Vec<i64> = sqlx::query_scalar(
        "SELECT a.id
         FROM articles a
         LEFT JOIN categories c ON c.id = a.category_id
         WHERE a.portal_id = $1
           AND ($2::text IS NULL OR a.locale = $2)
           AND ($3::text IS NULL OR c.slug = $3)
           AND ($4::text IS NULL OR (a.title ILIKE '%'||$4||'%' OR a.description ILIKE '%'||$4||'%' OR a.content ILIKE '%'||$4||'%'))
           AND ($5::bigint IS NULL OR a.author_id = $5)
           AND ($6::int IS NULL OR a.status = $6)
         ORDER BY a.id",
    )
    .bind(portal_id)
    .bind(locale)
    .bind(category_slug)
    .bind(query)
    .bind(author_id)
    .bind(status_filter)
    .fetch_all(db)
    .await?;
    Ok((true, matched))
}

#[derive(Clone)]
enum ArticleBulkAction {
    UpdateStatus(i32),
    UpdateCategory(i64),
    Delete,
}

async fn run_article_bulk_action(
    db: &Db,
    portal_id: i64,
    matched_ids: &[i64],
    action: ArticleBulkAction,
    skip_invalid: bool,
) -> Result<(), ApiError> {
    let mut tx = db.begin().await?;
    match action {
        ArticleBulkAction::UpdateStatus(status_num) => {
            let rows: Vec<(
                i64,
                i32,
                i32,
                Option<String>,
                Option<String>,
                Option<String>,
                Option<String>,
                chrono::NaiveDateTime,
            )> = sqlx::query_as(
                "SELECT id, account_id, status, title, content, draft_title, draft_content, updated_at
                 FROM articles WHERE portal_id=$1 AND id = ANY($2)",
            )
            .bind(portal_id)
            .bind(matched_ids)
            .fetch_all(&mut *tx)
            .await?;
            for (aid, acc_id, cur_status, title, content, draft_title, draft_content, updated_at) in
                rows
            {
                let has_unpublished =
                    cur_status == 1 && (draft_title.is_some() || draft_content.is_some());
                if has_unpublished {
                    if status_num == 1 {
                        let next_title = draft_title.or_else(|| title.clone());
                        let next_content = draft_content.or_else(|| content.clone());
                        if next_content
                            .as_deref()
                            .map(str::trim)
                            .is_none_or(str::is_empty)
                        {
                            if skip_invalid {
                                continue;
                            }
                            return Err(ApiError::bad("Content can't be blank"));
                        }
                        sqlx::query(
                            "UPDATE articles SET title=$1, content=$2, draft_title=NULL, draft_content=NULL, updated_at=now()
                             WHERE portal_id=$3 AND id=$4",
                        )
                        .bind(&next_title)
                        .bind(&next_content)
                        .bind(portal_id)
                        .bind(aid)
                        .execute(&mut *tx)
                        .await?;
                        record_article_version(
                            &mut tx,
                            i64::from(acc_id),
                            None,
                            aid,
                            cur_status,
                            title,
                            content,
                            Some(updated_at),
                            1,
                            next_title,
                            next_content,
                        )
                        .await?;
                    }
                    continue;
                }
                if status_num == 1 && content.as_deref().map(str::trim).is_none_or(str::is_empty) {
                    if skip_invalid {
                        continue;
                    }
                    return Err(ApiError::bad("Content can't be blank"));
                }
                sqlx::query(
                    "UPDATE articles SET status=$1, updated_at=now() WHERE portal_id=$2 AND id=$3",
                )
                .bind(status_num)
                .bind(portal_id)
                .bind(aid)
                .execute(&mut *tx)
                .await?;
                record_article_version(
                    &mut tx,
                    i64::from(acc_id),
                    None,
                    aid,
                    cur_status,
                    title.clone(),
                    content.clone(),
                    Some(updated_at),
                    status_num,
                    title,
                    content,
                )
                .await?;
            }
        }
        ArticleBulkAction::UpdateCategory(cid) => {
            sqlx::query(
                "UPDATE articles SET category_id=$1, updated_at=now() WHERE portal_id=$2 AND id = ANY($3)",
            )
            .bind(cid)
            .bind(portal_id)
            .bind(matched_ids)
            .execute(&mut *tx)
            .await?;
        }
        ArticleBulkAction::Delete => {
            sqlx::query("DELETE FROM article_versions WHERE article_id = ANY($1)")
                .bind(matched_ids)
                .execute(&mut *tx)
                .await?;
            sqlx::query(
                "UPDATE articles SET associated_article_id=NULL WHERE portal_id=$1 AND associated_article_id = ANY($2)",
            )
            .bind(portal_id)
            .bind(matched_ids)
            .execute(&mut *tx)
            .await?;
            sqlx::query("DELETE FROM articles WHERE portal_id=$1 AND id = ANY($2)")
                .bind(portal_id)
                .bind(matched_ids)
                .execute(&mut *tx)
                .await?;
        }
    }
    tx.commit().await?;
    Ok(())
}

async fn articles_bulk_update_status(
    State(st): State<AppState>,
    u: CurrentUser,
    Path((account, slug)): Path<(i64, String)>,
    Json(body): Json<Value>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    require_account(&st.db, &u, account)
        .await?
        .require_admin()?;
    let p = portal(&st.db, account, &slug).await?;
    let pid = id(&p);
    let (select_all, matched_ids) = resolve_bulk_article_ids(&st.db, pid, &body).await?;
    if matched_ids.is_empty() {
        return Err(ApiError::bad("No articles found to process"));
    }
    let status_str = body
        .get("status")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::bad("Invalid status value"))?;
    let status_num =
        status_number(status_str).map_err(|_| ApiError::bad("Invalid status value"))?;
    if select_all {
        let st_bg = st.clone();
        tokio::spawn(async move {
            let _ = run_article_bulk_action(
                &st_bg.db,
                pid,
                &matched_ids,
                ArticleBulkAction::UpdateStatus(status_num),
                true,
            )
            .await;
            st_bg.hub.to_account(
                account,
                "article.bulk_action_completed",
                json!({ "account_id": account }),
            );
        });
        return Ok((StatusCode::ACCEPTED, Json(json!({}))));
    }
    run_article_bulk_action(
        &st.db,
        pid,
        &matched_ids,
        ArticleBulkAction::UpdateStatus(status_num),
        false,
    )
    .await?;
    Ok((StatusCode::OK, Json(json!({}))))
}
async fn articles_bulk_update_category(
    State(st): State<AppState>,
    u: CurrentUser,
    Path((account, slug)): Path<(i64, String)>,
    Json(body): Json<Value>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    require_account(&st.db, &u, account)
        .await?
        .require_admin()?;
    let p = portal(&st.db, account, &slug).await?;
    let pid = id(&p);
    let (select_all, matched_ids) = resolve_bulk_article_ids(&st.db, pid, &body).await?;
    if matched_ids.is_empty() {
        return Err(ApiError::bad("No articles found to process"));
    }
    let cid = body
        .get("category_id")
        .and_then(|v| {
            v.as_i64()
                .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
        })
        .ok_or_else(|| ApiError::bad("Category not found in this portal"))?;
    let cat_ok: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM categories WHERE id=$1 AND portal_id=$2)")
            .bind(cid)
            .bind(pid)
            .fetch_one(&st.db)
            .await?;
    if !cat_ok {
        return Err(ApiError::bad("Category not found in this portal"));
    }
    if select_all {
        let st_bg = st.clone();
        tokio::spawn(async move {
            let _ = run_article_bulk_action(
                &st_bg.db,
                pid,
                &matched_ids,
                ArticleBulkAction::UpdateCategory(cid),
                true,
            )
            .await;
            st_bg.hub.to_account(
                account,
                "article.bulk_action_completed",
                json!({ "account_id": account }),
            );
        });
        return Ok((StatusCode::ACCEPTED, Json(json!({}))));
    }
    run_article_bulk_action(
        &st.db,
        pid,
        &matched_ids,
        ArticleBulkAction::UpdateCategory(cid),
        false,
    )
    .await?;
    Ok((StatusCode::OK, Json(json!({}))))
}
async fn articles_bulk_delete(
    State(st): State<AppState>,
    u: CurrentUser,
    Path((account, slug)): Path<(i64, String)>,
    Json(body): Json<Value>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    require_account(&st.db, &u, account)
        .await?
        .require_admin()?;
    let p = portal(&st.db, account, &slug).await?;
    let pid = id(&p);
    let (select_all, matched_ids) = resolve_bulk_article_ids(&st.db, pid, &body).await?;
    if matched_ids.is_empty() {
        return Err(ApiError::bad("No articles found to process"));
    }
    if select_all {
        let st_bg = st.clone();
        tokio::spawn(async move {
            let _ = run_article_bulk_action(
                &st_bg.db,
                pid,
                &matched_ids,
                ArticleBulkAction::Delete,
                true,
            )
            .await;
            st_bg.hub.to_account(
                account,
                "article.bulk_action_completed",
                json!({ "account_id": account }),
            );
        });
        return Ok((StatusCode::ACCEPTED, Json(json!({}))));
    }
    run_article_bulk_action(&st.db, pid, &matched_ids, ArticleBulkAction::Delete, false).await?;
    Ok((StatusCode::OK, Json(json!({}))))
}
async fn articles_bulk_translate(
    State(st): State<AppState>,
    u: CurrentUser,
    Path((account, slug)): Path<(i64, String)>,
    Json(body): Json<Value>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    require_account(&st.db, &u, account)
        .await?
        .require_admin()?;
    let p = portal(&st.db, account, &slug).await?;
    let pid = id(&p);
    let locale = body["locale"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::bad("locale is required"))?;
    let allowed = p["config"]["allowed_locales"]
        .as_array()
        .is_some_and(|a| a.iter().any(|v| v.as_str() == Some(locale)));
    if !allowed {
        return Err(ApiError::bad("Locale is not enabled on this portal"));
    }
    let category_id = body["category_id"].as_i64();
    if let Some(cid) = category_id {
        let cat_ok: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM categories WHERE portal_id=$1 AND id=$2 AND locale=$3 AND account_id=$4)",
        )
        .bind(pid)
        .bind(cid)
        .bind(locale)
        .bind(account)
        .fetch_one(&st.db)
        .await?;
        if !cat_ok {
            return Err(ApiError::bad("Category not found for target locale"));
        }
    }
    let ids = article_ids(&body);
    let sources: Vec<Value> = if ids.is_empty() {
        Vec::new()
    } else {
        sqlx::query_scalar("SELECT to_jsonb(a) FROM articles a WHERE portal_id=$1 AND id = ANY($2) AND account_id=$3")
            .bind(pid)
            .bind(&ids)
            .bind(account)
            .fetch_all(&st.db)
            .await?
    };
    if sources.is_empty() {
        return Err(ApiError::bad("No articles found to process"));
    }
    let root_ids: Vec<i64> = sources
        .iter()
        .map(|a| a["associated_article_id"].as_i64().unwrap_or_else(|| id(a)))
        .collect();
    let existing: Vec<Value> = sqlx::query_scalar(
        "SELECT to_jsonb(a) FROM articles a
         WHERE portal_id=$1 AND locale=$2 AND account_id=$4
           AND (id = ANY($3) OR associated_article_id = ANY($3))",
    )
    .bind(pid)
    .bind(locale)
    .bind(&root_ids)
    .bind(account)
    .fetch_all(&st.db)
    .await?;
    if existing
        .iter()
        .any(|a| a["associated_article_id"].is_null())
    {
        return Err(ApiError::bad("Cannot overwrite original article"));
    }
    let force = body["force"].as_bool().unwrap_or(false);
    if !existing.is_empty() && !force {
        let dups: Vec<Value> = existing
            .iter()
            .map(|a| json!({ "id": a["id"], "title": a["title"] }))
            .collect();
        return Ok((
            StatusCode::CONFLICT,
            Json(json!({ "duplicate_articles": dups })),
        ));
    }

    let mut tx = st.db.begin().await?;
    for src in &sources {
        let root_id = src["associated_article_id"]
            .as_i64()
            .unwrap_or_else(|| id(src));
        let title = src["title"].as_str().unwrap_or("Untitled");
        let content = src["content"].as_str().unwrap_or("");
        let description = src["description"].as_str().unwrap_or("");
        let dup_id: Option<i64> = sqlx::query_scalar(
            "SELECT id::bigint FROM articles WHERE portal_id=$1 AND locale=$2 AND associated_article_id=$3 AND account_id=$4 LIMIT 1",
        )
        .bind(pid)
        .bind(locale)
        .bind(root_id)
        .bind(account)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(did) = dup_id {
            sqlx::query(
                "UPDATE articles SET title=$2, content=$3, description=$4, category_id=COALESCE($5, category_id), updated_at=now() WHERE id=$1 AND account_id=$6",
            )
            .bind(did)
            .bind(title)
            .bind(content)
            .bind(description)
            .bind(category_id)
            .bind(account)
            .execute(&mut *tx)
            .await?;
        } else {
            let new_slug = format!(
                "{}-{}-{}",
                src["slug"].as_str().unwrap_or("article"),
                locale,
                &uuid::Uuid::new_v4().simple().to_string()[..6]
            );
            sqlx::query(
                "INSERT INTO articles(account_id, portal_id, category_id, author_id, associated_article_id, title, slug, content, description, locale, status, created_at, updated_at)
                 VALUES($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, 0, now(), now())",
            )
            .bind(account)
            .bind(pid)
            .bind(category_id)
            .bind(u.id)
            .bind(root_id)
            .bind(title)
            .bind(new_slug)
            .bind(content)
            .bind(description)
            .bind(locale)
            .execute(&mut *tx)
            .await?;
        }
    }
    tx.commit().await?;
    Ok((StatusCode::OK, Json(json!({}))))
}
// mirrors chatwoot/app/controllers/api/v1/accounts/search_controller.rb#articles
async fn search_articles(
    State(st): State<AppState>,
    u: CurrentUser,
    Path(account): Path<i64>,
    Query(q): Query<Params>,
) -> ApiResult {
    require_account(&st.db, &u, account).await?;
    let Some(term) = q.get("q").map(|s| s.trim()).filter(|s| !s.is_empty()) else {
        return Ok(Json(json!({ "payload": { "articles": [] } })));
    };
    let pat = format!("%{term}%");
    let offset = (page(&q) - 1) * 15;
    let since = q.get("since").and_then(|s| s.parse::<i64>().ok());
    let until = q.get("until").and_then(|s| s.parse::<i64>().ok());
    let rows: Vec<(
        i64,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        String,
        i32,
        Option<String>,
        i32,
        i64,
    )> = sqlx::query_as(
        "SELECT a.id::bigint, a.title, a.locale, a.content, a.slug, p.slug, a.account_id, c.name, a.status, extract(epoch from a.updated_at)::bigint
         FROM articles a
         JOIN portals p ON p.id = a.portal_id
         LEFT JOIN categories c ON c.id = a.category_id
         WHERE a.account_id = $1
           AND (a.title ILIKE $2 OR a.description ILIKE $2 OR a.content ILIKE $2)
           AND ($3::bigint IS NULL OR a.updated_at >= to_timestamp($3))
           AND ($4::bigint IS NULL OR a.updated_at <= to_timestamp($4))
         ORDER BY a.updated_at DESC
         LIMIT 15 OFFSET $5",
    )
    .bind(account)
    .bind(&pat)
    .bind(since)
    .bind(until)
    .bind(offset)
    .fetch_all(&st.db)
    .await?;
    let articles: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            let status = match r.8 {
                1 => "published",
                2 => "archived",
                _ => "draft",
            };
            json!({
                "id": r.0,
                "title": r.1,
                "locale": r.2,
                "content": r.3,
                "slug": r.4,
                "portal_slug": r.5,
                "account_id": r.6,
                "category_name": r.7,
                "status": status,
                "updated_at": r.9,
            })
        })
        .collect();
    Ok(Json(json!({ "payload": { "articles": articles } })))
}
const PORTAL_ACCESS_TTL_SECS: i64 = 7 * 24 * 60 * 60;

fn portal_visibility(p: &Value) -> &str {
    p["config"]["visibility"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or("public")
}

fn validate_portal_visibility(cfg: &Value) -> Result<(), ApiError> {
    if let Some(vis) = cfg.get("visibility").and_then(Value::as_str)
        && !matches!(vis, "public" | "private_with_password")
    {
        return Err(ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Invalid portal visibility".into(),
        ));
    }
    Ok(())
}

fn portal_password_salt(p: &Value) -> Option<&str> {
    p["password_digest"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(|digest| &digest[digest.len().saturating_sub(29)..])
}

fn portal_cookie_name(pid: i64) -> String {
    format!("portal_access_{pid}")
}

fn sign_portal_access_token(pid: i64, salt: &str, now_ts: i64) -> String {
    crate::common::sign_oauth_claims(
        "portal_access",
        &json!({
            "purpose": "portal_access",
            "portal_id": pid,
            "pw": salt,
            "exp": now_ts + PORTAL_ACCESS_TTL_SECS,
        }),
    )
}

fn verify_portal_access_token(p: &Value, token: &str, now_ts: i64) -> bool {
    let Some(expected_salt) = portal_password_salt(p) else {
        return false;
    };
    let Some(claims) = crate::common::verify_oauth_claims("portal_access", token) else {
        return false;
    };
    claims["purpose"].as_str() == Some("portal_access")
        && claims["portal_id"].as_i64() == Some(id(p))
        && claims["pw"].as_str() == Some(expected_salt)
        && claims["exp"].as_i64().is_some_and(|exp| exp > now_ts)
}

fn extract_cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    for part in raw.split(';') {
        if let Some((k, v)) = part.trim().split_once('=')
            && k.trim() == name
        {
            return Some(v.trim());
        }
    }
    None
}

fn is_portal_unlocked(p: &Value, headers: &HeaderMap) -> bool {
    if portal_visibility(p) != "private_with_password" {
        return true;
    }
    let cname = portal_cookie_name(id(p));
    extract_cookie(headers, &cname)
        .is_some_and(|tok| verify_portal_access_token(p, tok, chrono::Utc::now().timestamp()))
}

fn wants_html(headers: &HeaderMap) -> bool {
    headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|s| s.contains("text/html"))
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn render_portal_password_response(
    p: &Value,
    headers: &HeaderMap,
    return_to: &str,
    status: StatusCode,
    invalid_password: bool,
) -> Response {
    let mut resp = if wants_html(headers) {
        let slug = p["slug"].as_str().unwrap_or("");
        let name = html_escape(p["name"].as_str().unwrap_or("Help Center"));
        let ret = html_escape(return_to);
        let err_html = if invalid_password {
            "<p role=\"alert\" style=\"color:#dc2626;font-size:14px;margin:6px 0 0\">That password is incorrect. Try again.</p>"
        } else {
            ""
        };
        let html = format!(
            "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><meta name=\"robots\" content=\"noindex, nofollow\"><title>{name}</title></head><body style=\"font-family:system-ui,sans-serif;display:flex;min-height:100vh;align-items:center;justify-content:center;margin:0;padding:16px\"><main style=\"width:100%;max-width:360px\"><h1 style=\"font-size:20px;margin:0 0 6px\">This help center is password protected</h1><p style=\"font-size:14px;color:#475569;margin:0 0 16px\">Enter the password to continue.</p><form method=\"post\" action=\"/hc/{slug}/unlock\"><input type=\"hidden\" name=\"return_to\" value=\"{ret}\"><input type=\"password\" name=\"password\" required autofocus autocomplete=\"current-password\" placeholder=\"Password\" style=\"width:100%;box-sizing:border-box;height:40px;padding:0 12px;border:1px solid #cbd5e1;border-radius:8px;font-size:14px\">{err_html}<button type=\"submit\" style=\"width:100%;height:40px;margin-top:12px;border:0;border-radius:8px;background:#1f93ff;color:#fff;font-weight:500;cursor:pointer\">Continue</button></form></main></body></html>"
        );
        (
            status,
            [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
            html,
        )
            .into_response()
    } else {
        let msg = if invalid_password {
            "That password is incorrect. Try again."
        } else {
            "This help center is password protected"
        };
        (status, Json(json!({ "error": msg }))).into_response()
    };
    attach_no_store_noindex(&mut resp);
    resp
}

fn attach_no_store_noindex(resp: &mut Response) {
    resp.headers_mut().insert(
        "x-robots-tag",
        header::HeaderValue::from_static("noindex, nofollow"),
    );
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
}

fn enforce_portal_access(
    p: &Value,
    headers: &HeaderMap,
    return_to: &str,
) -> Result<(), Box<Response>> {
    if is_portal_unlocked(p, headers) {
        Ok(())
    } else {
        Err(Box::new(render_portal_password_response(
            p,
            headers,
            return_to,
            StatusCode::UNAUTHORIZED,
            false,
        )))
    }
}

fn safe_return_path(slug: &str, return_to: Option<&str>) -> String {
    let home = format!("/hc/{slug}");
    match return_to.map(str::trim) {
        Some(rt) if rt.starts_with(&format!("{home}/")) || rt == home => rt.to_string(),
        _ => home,
    }
}

async fn public_redirect(
    State(st): State<AppState>,
    headers: HeaderMap,
    Path(slug): Path<String>,
) -> Result<Response, PublicPortalError> {
    let p = public_portal_row(&st.db, &slug).await?;
    if let Err(resp) = enforce_portal_access(&p, &headers, &format!("/hc/{slug}")) {
        return Ok(*resp);
    }
    let mut resp =
        Redirect::temporary(&format!("/hc/{}/{}", slug, default_locale(&p))).into_response();
    if portal_visibility(&p) == "private_with_password" {
        attach_no_store_noindex(&mut resp);
    }
    Ok(resp)
}

async fn public_portal_unlock(
    State(st): State<AppState>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    body: Bytes,
) -> Result<Response, PublicPortalError> {
    let p = public_portal_row(&st.db, &slug).await?;
    let ip = headers
        .get("x-forwarded-for")
        .or_else(|| headers.get("x-real-ip"))
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(',').next())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("unknown");
    if let Some(retry) =
        crate::auth::check_window_rate_limit(&st.db, &format!("portal_unlock:{ip}:{slug}"), 300, 10)
            .await
    {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            format!("Retry later in {retry}s"),
        )
        .into());
    }

    let (password, return_to) = if let Ok(v) = serde_json::from_slice::<Value>(&body) {
        (
            v["password"].as_str().unwrap_or("").to_string(),
            v["return_to"].as_str().map(str::to_string),
        )
    } else {
        let mut pw = String::new();
        let mut ret = None;
        for (k, v) in url::form_urlencoded::parse(&body) {
            if k == "password" {
                pw = v.into_owned();
            } else if k == "return_to" {
                ret = Some(v.into_owned());
            }
        }
        (pw, ret)
    };

    let target = safe_return_path(&slug, return_to.as_deref());
    if portal_visibility(&p) != "private_with_password" {
        return Ok(Redirect::to(&target).into_response());
    }

    let digest = p["password_digest"].as_str().unwrap_or("").to_string();
    let ok = !digest.is_empty() && crate::auth::verify_password_async(password, digest).await;
    if !ok {
        return Ok(render_portal_password_response(
            &p,
            &headers,
            &target,
            StatusCode::UNPROCESSABLE_ENTITY,
            true,
        ));
    }

    let salt = portal_password_salt(&p).unwrap_or("");
    let tok = sign_portal_access_token(id(&p), salt, chrono::Utc::now().timestamp());
    let cname = portal_cookie_name(id(&p));
    let is_https = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("https"));
    let secure = if is_https { "; Secure" } else { "" };
    let cookie = format!(
        "{cname}={tok}; Path=/hc/{slug}; Max-Age={PORTAL_ACCESS_TTL_SECS}; HttpOnly; SameSite=Lax{secure}"
    );
    let mut resp = if !wants_html(&headers)
        && headers
            .get(header::ACCEPT)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|s| s.contains("application/json"))
    {
        (
            StatusCode::OK,
            Json(json!({ "unlocked": true, "redirect_to": target })),
        )
            .into_response()
    } else {
        Redirect::to(&target).into_response()
    };
    if let Ok(hv) = header::HeaderValue::from_str(&cookie) {
        resp.headers_mut().insert(header::SET_COOKIE, hv);
    }
    attach_no_store_noindex(&mut resp);
    Ok(resp)
}
fn public_locale_codes(portal: &Value) -> Vec<String> {
    let allowed: Vec<String> = portal["config"]["allowed_locales"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .filter(|v: &Vec<String>| !v.is_empty())
        .unwrap_or_else(|| vec!["en".into()]);
    let draft: Vec<&str> = portal["config"]["draft_locales"]
        .as_array()
        .map(|arr| arr.iter().filter_map(|v| v.as_str()).collect())
        .unwrap_or_default();
    allowed
        .into_iter()
        .filter(|loc| !draft.contains(&loc.as_str()))
        .collect()
}

fn portal_help_center_url(portal: &Value, frontend_url: &str) -> String {
    let slug = portal["slug"].as_str().unwrap_or("");
    let base = portal["custom_domain"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .map(|s| {
            if s.contains("://") {
                s.trim_end_matches('/').to_string()
            } else {
                format!("https://{}", s.trim_end_matches('/'))
            }
        })
        .unwrap_or_else(|| {
            std::env::var("HELPCENTER_URL")
                .ok()
                .map(|s| s.trim_end_matches('/').to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| frontend_url.trim_end_matches('/').to_string())
        });
    format!("{base}/hc/{slug}")
}

fn canonical_url_for(
    portal: &Value,
    frontend_url: &str,
    locale: Option<&str>,
    suffix: &str,
    is_plain: bool,
    is_preview: bool,
    article_noindex: bool,
) -> Option<String> {
    if is_plain
        || is_preview
        || article_noindex
        || portal["config"]["disable_search_indexing"]
            .as_bool()
            .unwrap_or(false)
    {
        return None;
    }
    let public_locales = public_locale_codes(portal);
    if let Some(loc) = locale
        && !public_locales.iter().any(|l| l == loc)
    {
        return None;
    }
    let base = portal_help_center_url(portal, frontend_url);
    if suffix.is_empty() {
        Some(base)
    } else {
        Some(format!("{base}/{suffix}"))
    }
}

fn attach_canonical_header(resp: &mut Response, canonical: Option<&str>) {
    if let Some(url) = canonical
        && let Ok(hv) = header::HeaderValue::from_str(&format!("<{url}>; rel=\"canonical\""))
    {
        resp.headers_mut().insert(header::LINK, hv);
    }
}

async fn public_portal(
    State(st): State<AppState>,
    headers: HeaderMap,
    Path((slug, locale)): Path<(String, String)>,
    Query(q): Query<Params>,
) -> Result<Response, PublicPortalError> {
    let p = public_portal_row(&st.db, &slug).await?;
    let locale = locale.strip_suffix(".json").unwrap_or(&locale);
    if let Err(resp) = enforce_portal_access(&p, &headers, &format!("/hc/{slug}/{locale}")) {
        return Ok(*resp);
    }
    let is_plain = q.get("plain").is_some_and(|v| v == "true");
    let canonical = canonical_url_for(
        &p,
        &st.frontend_url,
        Some(locale),
        locale,
        is_plain,
        false,
        false,
    );
    let mut body = public_portal_json(&st.db, &p).await?;
    body["canonical_url"] = json!(canonical);
    let mut resp = Json(body).into_response();
    attach_canonical_header(&mut resp, canonical.as_deref());
    if portal_visibility(&p) == "private_with_password" {
        attach_no_store_noindex(&mut resp);
    }
    Ok(resp)
}
async fn public_categories(
    State(st): State<AppState>,
    headers: HeaderMap,
    Path((slug, locale)): Path<(String, String)>,
) -> Result<Response, PublicPortalError> {
    let p = public_portal_row(&st.db, &slug).await?;
    if let Err(resp) =
        enforce_portal_access(&p, &headers, &format!("/hc/{slug}/{locale}/categories"))
    {
        return Ok(*resp);
    }
    let rows: Vec<Value> = sqlx::query_scalar(
        "SELECT to_jsonb(c) FROM categories c WHERE portal_id=$1 ORDER BY position",
    )
    .bind(id(&p))
    .fetch_all(&st.db)
    .await?;
    let mut out = Vec::new();
    for c in rows {
        out.push(category_json(&st.db, &c, None, true).await?);
    }
    let mut resp = Json(json!({"payload":out})).into_response();
    if portal_visibility(&p) == "private_with_password" {
        attach_no_store_noindex(&mut resp);
    }
    Ok(resp)
}
async fn public_articles_impl(
    db: &Db,
    frontend_url: &str,
    headers: &HeaderMap,
    slug: &str,
    locale: &str,
    q: &Params,
    category: Option<&str>,
) -> Result<Result<(Value, Option<String>, bool), Box<Response>>, PublicPortalError> {
    let p = public_portal_row(db, slug).await?;
    let suffix = match category {
        Some(cat) => format!("{locale}/categories/{cat}"),
        None => format!("{locale}/articles"),
    };
    if let Err(resp) = enforce_portal_access(&p, headers, &format!("/hc/{slug}/{suffix}")) {
        return Ok(Err(resp));
    }
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM articles WHERE portal_id=$1 AND locale=$2 AND status=1",
    )
    .bind(id(&p))
    .bind(locale)
    .fetch_one(db)
    .await?;
    let query = q.get("query").filter(|s| !s.trim().is_empty());
    let limit = q
        .get("per_page")
        .map(|s| s.parse::<i64>().unwrap_or(25).clamp(1, 100))
        .unwrap_or(i64::MAX);
    let offset = if limit == i64::MAX {
        0
    } else {
        (page(q) - 1) * limit
    };
    let rows:Vec<Value>=sqlx::query_scalar("SELECT to_jsonb(a) FROM articles a LEFT JOIN categories c ON c.id=a.category_id WHERE a.portal_id=$1 AND a.status=1 AND a.locale=$2 AND ($3::text IS NULL OR a.title ILIKE '%'||$3||'%' OR a.content ILIKE '%'||$3||'%' OR a.description ILIKE '%'||$3||'%') AND ($4::text IS NULL OR c.slug=$4) ORDER BY CASE WHEN $5 THEN a.views END DESC, a.position ASC LIMIT $6 OFFSET $7").bind(id(&p)).bind(locale).bind(query).bind(category).bind(q.get("sort").is_some_and(|s|s=="views")).bind(limit).bind(offset).fetch_all(db).await?;
    let mut out = Vec::new();
    for a in rows {
        out.push(article_json(db, &a, true).await?);
    }
    let is_plain = q.get("plain").is_some_and(|v| v == "true");
    let canonical = canonical_url_for(
        &p,
        frontend_url,
        Some(locale),
        &suffix,
        is_plain,
        false,
        false,
    );
    Ok(Ok((
        json!({"payload":out,"meta":{"articles_count":count},"canonical_url":canonical}),
        canonical,
        portal_visibility(&p) == "private_with_password",
    )))
}
async fn public_articles(
    State(st): State<AppState>,
    headers: HeaderMap,
    Path((slug, locale)): Path<(String, String)>,
    Query(q): Query<Params>,
) -> Result<Response, PublicPortalError> {
    let (body, canonical, protected) =
        match public_articles_impl(&st.db, &st.frontend_url, &headers, &slug, &locale, &q, None)
            .await?
        {
            Ok(v) => v,
            Err(resp) => return Ok(*resp),
        };
    let mut resp = Json(body).into_response();
    attach_canonical_header(&mut resp, canonical.as_deref());
    if protected {
        attach_no_store_noindex(&mut resp);
    }
    Ok(resp)
}
async fn public_category_articles(
    State(st): State<AppState>,
    headers: HeaderMap,
    Path((slug, locale, category)): Path<(String, String, String)>,
    Query(q): Query<Params>,
) -> Result<Response, PublicPortalError> {
    let (body, canonical, protected) = match public_articles_impl(
        &st.db,
        &st.frontend_url,
        &headers,
        &slug,
        &locale,
        &q,
        Some(&category),
    )
    .await?
    {
        Ok(v) => v,
        Err(resp) => return Ok(*resp),
    };
    let mut resp = Json(body).into_response();
    attach_canonical_header(&mut resp, canonical.as_deref());
    if protected {
        attach_no_store_noindex(&mut resp);
    }
    Ok(resp)
}
async fn public_article(
    State(st): State<AppState>,
    headers: HeaderMap,
    Path((slug, article)): Path<(String, String)>,
    Query(q): Query<Params>,
) -> Result<Response, PublicPortalError> {
    let p = public_portal_row(&st.db, &slug).await?;
    if let Err(resp) =
        enforce_portal_access(&p, &headers, &format!("/hc/{slug}/articles/{article}"))
    {
        return Ok(*resp);
    }
    let preview_aid = q.get("preview_token").and_then(|tok| {
        let claims = crate::common::verify_oauth_claims("article_preview", tok)?;
        if claims["purpose"].as_str() == Some("article_preview")
            && claims["portal_id"].as_i64() == Some(id(&p))
        {
            claims["article_id"].as_i64()
        } else {
            None
        }
    });
    if let Some(stem) = article.strip_suffix(".png") {
        let aid: Option<(i64, i32)> = sqlx::query_as(
            "SELECT id::bigint, status FROM articles WHERE portal_id=$1 AND slug=$2 LIMIT 1",
        )
        .bind(id(&p))
        .bind(stem)
        .fetch_optional(&st.db)
        .await?;
        let Some((aid, status)) = aid else {
            return Err(ApiError::not_found().into());
        };
        if status == 1 && preview_aid != Some(aid) {
            sqlx::query("UPDATE articles SET views = COALESCE(views, 0) + 1 WHERE id = $1")
                .bind(aid)
                .execute(&st.db)
                .await?;
        }
        // 1x1 transparent PNG
        const PIXEL: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00,
            0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        return Ok((
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, "image/png"),
                (header::CACHE_CONTROL, "private, max-age=86400"),
            ],
            PIXEL,
        )
            .into_response());
    }
    if let Some(stem) = article.strip_suffix(".md") {
        let a: Value = sqlx::query_scalar(
            "SELECT to_jsonb(a) FROM articles a WHERE portal_id=$1 AND slug=$2 AND (status=1 OR id=$3)",
        )
        .bind(id(&p))
        .bind(stem)
        .bind(preview_aid.unwrap_or(-1))
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(ApiError::not_found)?;
        let content = a["content"].as_str().unwrap_or("").to_string();
        let mut resp = (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "text/markdown; charset=utf-8")],
            content,
        )
            .into_response();
        if preview_aid.is_some() && a["status"].as_i64() != Some(1) {
            resp.headers_mut()
                .insert("x-robots-tag", header::HeaderValue::from_static("noindex"));
        }
        return Ok(resp);
    }
    let article = article.strip_suffix(".json").unwrap_or(&article);
    let a: Value = sqlx::query_scalar(
        "SELECT to_jsonb(a) FROM articles a WHERE portal_id=$1 AND slug=$2 AND (status=1 OR id=$3)",
    )
    .bind(id(&p))
    .bind(article)
    .bind(preview_aid.unwrap_or(-1))
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(ApiError::not_found)?;
    let is_preview = preview_aid.is_some() && a["status"].as_i64() != Some(1);
    let is_plain = q.get("plain").is_some_and(|v| v == "true");
    let article_noindex = a["meta"]["noindex"].as_bool().unwrap_or(false);
    let art_locale = a["locale"].as_str();
    let canonical = canonical_url_for(
        &p,
        &st.frontend_url,
        art_locale,
        &format!("articles/{article}"),
        is_plain,
        is_preview,
        article_noindex,
    );
    let mut body = article_json(&st.db, &a, true).await?;
    body["canonical_url"] = json!(canonical);
    let mut resp = Json(body).into_response();
    if is_preview || article_noindex {
        resp.headers_mut()
            .insert("x-robots-tag", header::HeaderValue::from_static("noindex"));
    }
    attach_canonical_header(&mut resp, canonical.as_deref());
    Ok(resp)
}

async fn public_sitemap(
    State(st): State<AppState>,
    headers: HeaderMap,
    Path(slug): Path<String>,
) -> Result<Response, PublicPortalError> {
    let p = public_portal_row(&st.db, &slug).await?;
    if let Err(resp) = enforce_portal_access(&p, &headers, &format!("/hc/{slug}/sitemap.xml")) {
        return Ok(*resp);
    }
    let disable_index = p["config"]["disable_search_indexing"]
        .as_bool()
        .unwrap_or(false);
    let public_locales = public_locale_codes(&p);
    let base_url = portal_help_center_url(&p, &st.frontend_url);
    let rows: Vec<(String, String)> = if disable_index || public_locales.is_empty() {
        Vec::new()
    } else {
        sqlx::query_as(
            "SELECT a.slug, to_char(a.updated_at AT TIME ZONE 'UTC', 'YYYY-MM-DD')
             FROM articles a
             LEFT JOIN categories c ON c.id = a.category_id
             WHERE a.portal_id = $1
               AND a.status = 1
               AND COALESCE(c.locale, a.locale) = ANY($2::text[])
               AND COALESCE((a.meta->>'noindex')::boolean, false) = false
             ORDER BY a.id",
        )
        .bind(id(&p))
        .bind(&public_locales)
        .fetch_all(&st.db)
        .await?
    };
    let mut xml = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">\n",
    );
    for (art_slug, lastmod) in rows {
        xml.push_str(&format!(
            "  <url>\n    <loc>{base_url}/articles/{art_slug}</loc>\n    <lastmod>{lastmod}</lastmod>\n  </url>\n"
        ));
    }
    xml.push_str("</urlset>\n");
    let mut resp = (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/xml; charset=utf-8")],
        xml,
    )
        .into_response();
    if portal_visibility(&p) == "private_with_password" {
        attach_no_store_noindex(&mut resp);
    }
    Ok(resp)
}

async fn public_search(
    State(st): State<AppState>,
    headers: HeaderMap,
    Path((slug, locale)): Path<(String, String)>,
    Query(mut q): Query<Params>,
) -> Result<Response, PublicPortalError> {
    let p = public_portal_row(&st.db, &slug).await?;
    if let Err(resp) = enforce_portal_access(&p, &headers, &format!("/hc/{slug}/{locale}/search")) {
        return Ok(*resp);
    }
    let mut resp = if q.get("query").is_none_or(|s| s.trim().is_empty()) {
        Json(json!({ "payload": [], "meta": { "articles_count": 0 } })).into_response()
    } else {
        q.entry("per_page".into()).or_insert_with(|| "10".into());
        let (body, _, _) = match public_articles_impl(
            &st.db,
            &st.frontend_url,
            &headers,
            &slug,
            &locale,
            &q,
            None,
        )
        .await?
        {
            Ok(v) => v,
            Err(resp) => return Ok(*resp),
        };
        Json(body).into_response()
    };
    resp.headers_mut()
        .insert("x-robots-tag", header::HeaderValue::from_static("noindex"));
    if portal_visibility(&p) == "private_with_password" {
        attach_no_store_noindex(&mut resp);
    }
    Ok(resp)
}

async fn public_category_show(
    State(st): State<AppState>,
    headers: HeaderMap,
    Path((slug, locale, category)): Path<(String, String, String)>,
    Query(q): Query<Params>,
) -> Result<Response, PublicPortalError> {
    let p = public_portal_row(&st.db, &slug).await?;
    let category = category.strip_suffix(".json").unwrap_or(&category);
    if let Err(resp) = enforce_portal_access(
        &p,
        &headers,
        &format!("/hc/{slug}/{locale}/categories/{category}"),
    ) {
        return Ok(*resp);
    }
    let c: Value = sqlx::query_scalar(
        "SELECT to_jsonb(c) FROM categories c WHERE portal_id=$1 AND locale=$2 AND slug=$3 LIMIT 1",
    )
    .bind(id(&p))
    .bind(&locale)
    .bind(category)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(ApiError::not_found)?;
    let mut cat = category_json(&st.db, &c, Some(&locale), true).await?;
    let rows: Vec<Value> = sqlx::query_scalar(
        "SELECT to_jsonb(a) FROM articles a WHERE a.portal_id=$1 AND a.category_id=$2 AND a.status=1 ORDER BY a.position ASC",
    )
    .bind(id(&p))
    .bind(id(&c))
    .fetch_all(&st.db)
    .await?;
    let mut arts = Vec::new();
    for a in rows {
        arts.push(article_json(&st.db, &a, true).await?);
    }
    let is_plain = q.get("plain").is_some_and(|v| v == "true");
    let canonical = canonical_url_for(
        &p,
        &st.frontend_url,
        Some(&locale),
        &format!("{locale}/categories/{category}"),
        is_plain,
        false,
        false,
    );
    cat["articles"] = json!(arts);
    cat["canonical_url"] = json!(canonical);
    let mut resp = Json(cat).into_response();
    attach_canonical_header(&mut resp, canonical.as_deref());
    if portal_visibility(&p) == "private_with_password" {
        attach_no_store_noindex(&mut resp);
    }
    Ok(resp)
}

const FOOTER_COLUMN_LIMIT: usize = 4;
const FOOTER_LINK_LIMIT: usize = 8;

/// Mirrors Chatwoot `PortalConfigSchema::FOOTER_LINK_SCHEMA` URL rule (`^https?://[^\s/?#]\S*$`).
fn is_valid_footer_url(url: &str) -> bool {
    let has_http_scheme = url.starts_with("http://") || url.starts_with("https://");
    if !has_http_scheme || url.chars().any(char::is_whitespace) {
        return false;
    }
    let after_scheme = if let Some(rest) = url.strip_prefix("https://") {
        rest
    } else if let Some(rest) = url.strip_prefix("http://") {
        rest
    } else {
        return false;
    };
    let Some(first) = after_scheme.chars().next() else {
        return false;
    };
    if matches!(first, '/' | '?' | '#') {
        return false;
    }
    url::Url::parse(url).ok().is_some_and(|parsed| {
        matches!(parsed.scheme(), "http" | "https")
            && parsed.host_str().is_some_and(|h| !h.is_empty())
    })
}

/// Validates custom footer fields in `portal.config` per Chatwoot `#16918`.
fn validate_portal_footer_config(cfg: &Value) -> Result<(), ApiError> {
    if let Some(ft) = cfg.get("footer_text")
        && !ft.is_null()
        && !ft.is_string()
    {
        return Err(ApiError::bad("Footer text must be a string"));
    }
    let Some(cols_val) = cfg.get("footer_columns") else {
        return Ok(());
    };
    if cols_val.is_null() {
        return Ok(());
    }
    let Some(cols) = cols_val.as_array() else {
        return Err(ApiError::bad("Footer columns must be an array"));
    };
    if cols.len() > FOOTER_COLUMN_LIMIT {
        return Err(ApiError::bad("Footer can have at most 4 columns"));
    }
    for col in cols {
        let Some(col_obj) = col.as_object() else {
            return Err(ApiError::bad("Invalid footer column"));
        };
        if col_obj.keys().any(|k| k != "name" && k != "links") {
            return Err(ApiError::bad("Unknown key in footer column"));
        }
        if let Some(name) = col_obj.get("name")
            && !name.is_null()
            && !name.is_string()
        {
            return Err(ApiError::bad("Footer column name must be a string"));
        }
        let Some(links) = col_obj.get("links").and_then(Value::as_array) else {
            return Err(ApiError::bad("Footer column links are required"));
        };
        if links.len() > FOOTER_LINK_LIMIT {
            return Err(ApiError::bad("Footer column can have at most 8 links"));
        }
        for link in links {
            let Some(link_obj) = link.as_object() else {
                return Err(ApiError::bad("Invalid footer link"));
            };
            if link_obj.len() != 2
                || !link_obj.contains_key("label")
                || !link_obj.contains_key("url")
            {
                return Err(ApiError::bad("Footer link requires only label and url"));
            }
            let Some(label) = link_obj.get("label").and_then(Value::as_str) else {
                return Err(ApiError::bad("Footer link label must be a string"));
            };
            if label.trim().is_empty() {
                return Err(ApiError::bad("Footer link label can't be blank"));
            }
            let Some(url) = link_obj.get("url").and_then(Value::as_str) else {
                return Err(ApiError::bad("Footer link url must be a string"));
            };
            if !is_valid_footer_url(url) {
                return Err(ApiError::bad("Footer link url must be a valid http(s) URL"));
            }
        }
    }
    Ok(())
}

const MAX_ARTICLE_VERSIONS: i64 = 20;

fn should_record_article_version(
    old_status: i32,
    new_status: i32,
    old_title: Option<&str>,
    new_title: Option<&str>,
    old_content: Option<&str>,
    new_content: Option<&str>,
) -> bool {
    let published_text_changed = new_status == 1
        && (old_status != 1 || old_title != new_title || old_content != new_content);
    let left_published = old_status == 1 && new_status != 1;
    published_text_changed || left_published
}

#[allow(clippy::too_many_arguments)]
async fn record_article_version(
    conn: &mut sqlx::PgConnection,
    account_id: i64,
    user_id: Option<i64>,
    article_id: i64,
    old_status: i32,
    old_title: Option<String>,
    old_content: Option<String>,
    old_updated_at: Option<chrono::NaiveDateTime>,
    new_status: i32,
    new_title: Option<String>,
    new_content: Option<String>,
) -> Result<(), sqlx::Error> {
    if !should_record_article_version(
        old_status,
        new_status,
        old_title.as_deref(),
        new_title.as_deref(),
        old_content.as_deref(),
        new_content.as_deref(),
    ) {
        return Ok(());
    }
    let existing_count: i64 =
        sqlx::query_scalar("SELECT count(*)::bigint FROM article_versions WHERE article_id=$1")
            .bind(article_id)
            .fetch_one(&mut *conn)
            .await?;
    if existing_count == 0 && old_status == 1 {
        sqlx::query(
            "INSERT INTO article_versions (account_id, article_id, user_id, title, content, created_at, updated_at)
             VALUES ($1, $2, NULL, $3, $4, COALESCE($5, now()), COALESCE($5, now()))",
        )
        .bind(account_id)
        .bind(article_id)
        .bind(old_title)
        .bind(old_content)
        .bind(old_updated_at)
        .execute(&mut *conn)
        .await?;
    }
    if new_status != 1 {
        return Ok(());
    }
    let latest: Option<(Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT title, content FROM article_versions WHERE article_id=$1 ORDER BY created_at DESC, id DESC LIMIT 1",
    )
    .bind(article_id)
    .fetch_optional(&mut *conn)
    .await?;
    if latest.as_ref().is_some_and(|(lt, lc)| {
        lt.as_deref() == new_title.as_deref() && lc.as_deref() == new_content.as_deref()
    }) {
        return Ok(());
    }
    sqlx::query(
        "INSERT INTO article_versions (account_id, article_id, user_id, title, content, created_at, updated_at)
         VALUES ($1, $2, $3, $4, $5, now(), now())",
    )
    .bind(account_id)
    .bind(article_id)
    .bind(user_id)
    .bind(new_title)
    .bind(new_content)
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        "DELETE FROM article_versions WHERE id IN (
            SELECT id FROM article_versions WHERE article_id=$1 ORDER BY created_at DESC, id DESC OFFSET $2
        )",
    )
    .bind(article_id)
    .bind(MAX_ARTICLE_VERSIONS)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

async fn ensure_article_version_history_enabled(db: &Db, account_id: i64) -> Result<(), ApiError> {
    if !crate::common::account_feature_enabled(db, account_id, "article_version_history").await? {
        return Err(ApiError::forbidden());
    }
    Ok(())
}

fn version_json(
    id: i64,
    article_id: i64,
    title: Option<String>,
    created_at: i64,
    user: Option<(i64, Option<String>, Option<String>, Option<String>)>,
) -> Value {
    let user_val = match user {
        Some((uid, name, display_name, _avatar)) => json!({
            "id": uid,
            "name": name,
            "available_name": display_name.or(name),
            "thumbnail": "",
        }),
        None => Value::Null,
    };
    json!({
        "id": id,
        "article_id": article_id,
        "title": title,
        "created_at": created_at,
        "user": user_val,
    })
}

async fn article_versions_index(
    State(st): State<AppState>,
    u: CurrentUser,
    Path((account, slug, aid)): Path<(i64, String, i64)>,
) -> ApiResult {
    require_account(&st.db, &u, account).await?;
    ensure_article_version_history_enabled(&st.db, account).await?;
    let p = portal(&st.db, account, &slug).await?;
    let _ = article_row(&st.db, id(&p), aid).await?;
    let rows: Vec<(
        i64,
        i64,
        Option<String>,
        i64,
        Option<i64>,
        Option<String>,
        Option<String>,
    )> = sqlx::query_as(
        "SELECT v.id::bigint, v.article_id::bigint, v.title,
                EXTRACT(EPOCH FROM v.created_at)::bigint,
                u.id::bigint, u.name, u.display_name
         FROM article_versions v
         LEFT JOIN users u ON u.id = v.user_id
         WHERE v.article_id = $1 AND v.account_id = $2
         ORDER BY v.created_at DESC, v.id DESC",
    )
    .bind(aid)
    .bind(account)
    .fetch_all(&st.db)
    .await?;
    let payload: Vec<Value> = rows
        .into_iter()
        .map(|(vid, art_id, title, created_at, uid, uname, dname)| {
            let user = uid.map(|id| (id, uname, dname, None));
            version_json(vid, art_id, title, created_at, user)
        })
        .collect();
    Ok(Json(json!({ "payload": payload })))
}

async fn article_versions_show(
    State(st): State<AppState>,
    u: CurrentUser,
    Path((account, slug, aid, version_id)): Path<(i64, String, i64, i64)>,
) -> ApiResult {
    require_account(&st.db, &u, account).await?;
    ensure_article_version_history_enabled(&st.db, account).await?;
    let p = portal(&st.db, account, &slug).await?;
    let _ = article_row(&st.db, id(&p), aid).await?;
    let row: (
        i64,
        i64,
        Option<String>,
        Option<String>,
        i64,
        Option<i64>,
        Option<String>,
        Option<String>,
    ) = sqlx::query_as(
        "SELECT v.id::bigint, v.article_id::bigint, v.title, v.content,
                EXTRACT(EPOCH FROM v.created_at)::bigint,
                u.id::bigint, u.name, u.display_name
         FROM article_versions v
         LEFT JOIN users u ON u.id = v.user_id
         WHERE v.id = $1 AND v.article_id = $2 AND v.account_id = $3",
    )
    .bind(version_id)
    .bind(aid)
    .bind(account)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(ApiError::not_found)?;
    let (vid, art_id, title, content, created_at, uid, uname, dname) = row;
    let user = uid.map(|id| (id, uname, dname, None));
    let mut obj = version_json(vid, art_id, title, created_at, user);
    obj["content"] = json!(content);
    Ok(Json(json!({ "payload": obj })))
}

async fn article_versions_restore(
    State(st): State<AppState>,
    u: CurrentUser,
    Path((account, slug, aid, version_id)): Path<(i64, String, i64, i64)>,
) -> ApiResult {
    require_account(&st.db, &u, account)
        .await?
        .require_admin()?;
    ensure_article_version_history_enabled(&st.db, account).await?;
    let p = portal(&st.db, account, &slug).await?;
    let pid = id(&p);
    let art = article_row(&st.db, pid, aid).await?;
    let (v_title, v_content): (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT title, content FROM article_versions WHERE id=$1 AND article_id=$2 AND account_id=$3",
    )
    .bind(version_id)
    .bind(aid)
    .bind(account)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(ApiError::not_found)?;
    let updated: Value = if art["status"].as_i64() == Some(1) {
        let same = art["title"].as_str() == v_title.as_deref()
            && art["content"].as_str() == v_content.as_deref();
        if same {
            sqlx::query_scalar(
                "UPDATE articles SET draft_title=NULL, draft_content=NULL WHERE id=$1 AND portal_id=$2 RETURNING to_jsonb(articles.*)",
            )
            .bind(aid)
            .bind(pid)
            .fetch_one(&st.db)
            .await?
        } else {
            sqlx::query_scalar(
                "UPDATE articles SET draft_title=$3, draft_content=$4 WHERE id=$1 AND portal_id=$2 RETURNING to_jsonb(articles.*)",
            )
            .bind(aid)
            .bind(pid)
            .bind(v_title)
            .bind(v_content)
            .fetch_one(&st.db)
            .await?
        }
    } else {
        sqlx::query_scalar(
            "UPDATE articles SET title=$3, content=$4, draft_title=NULL, draft_content=NULL, updated_at=now() WHERE id=$1 AND portal_id=$2 RETURNING to_jsonb(articles.*)",
        )
        .bind(aid)
        .bind(pid)
        .bind(v_title)
        .bind(v_content)
        .fetch_one(&st.db)
        .await?
    };
    Ok(Json(json!({
        "payload": article_json(&st.db, &updated, false).await?
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Run only against an explicitly supplied disposable PostgreSQL database.
    #[tokio::test]
    #[ignore = "requires PORTAL_TEST_DATABASE_URL for temporary tables"]
    async fn suspended_portal_public_handlers_return_uncacheable_empty_404() {
        let url = std::env::var("PORTAL_TEST_DATABASE_URL").expect("disposable test database URL");
        let db = crate::tenant::Db::new(
            sqlx::postgres::PgPoolOptions::new()
                .max_connections(1)
                .connect(&url)
                .await
                .unwrap(),
            false,
        );
        sqlx::query("CREATE TEMP TABLE accounts (id integer, status integer)")
            .execute(&db)
            .await
            .unwrap();
        sqlx::query("CREATE TEMP TABLE portals (id integer, account_id integer, slug text, archived boolean, config jsonb)")
            .execute(&db).await.unwrap();
        sqlx::query("INSERT INTO accounts VALUES (1, 1)")
            .execute(&db)
            .await
            .unwrap();
        sqlx::query("INSERT INTO portals VALUES (1, 1, 'docs', false, '{}')")
            .execute(&db)
            .await
            .unwrap();
        let st = AppState {
            db: db.clone(),
            hub: crate::cable::Hub::default(),
            public_dir: std::path::PathBuf::new(),
            frontend_url: "http://localhost".into(),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/hc/docs", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(listener, public_routes().with_state(st))
                .await
                .unwrap();
        });
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        for path in [
            "",
            "/unlock",
            "/en",
            "/en/search",
            "/en/categories",
            "/en/categories.json",
            "/en/articles",
            "/en/articles.json",
            "/en/categories/category/articles",
            "/en/categories/category",
            "/sitemap.xml",
            "/articles/article",
            "/articles/article.md",
            "/articles/article.png",
        ] {
            let url = format!("{base}{path}");
            let req = if path == "/unlock" {
                client.post(url)
            } else {
                client.get(url)
            };
            let response = req.send().await.unwrap();
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
            assert_eq!(
                response.headers()[header::CACHE_CONTROL],
                "no-store",
                "{path}"
            );
            assert!(response.bytes().await.unwrap().is_empty(), "{path}");
        }
        sqlx::query("UPDATE pg_temp.accounts SET status = 0 WHERE id = 1")
            .execute(&db)
            .await
            .unwrap();
        assert_eq!(
            client.get(base).send().await.unwrap().status(),
            StatusCode::TEMPORARY_REDIRECT
        );
        server.abort();
    }

    #[test]
    fn article_version_recording_rules() {
        assert!(should_record_article_version(
            0,
            1,
            Some("Draft"),
            Some("Live"),
            Some("A"),
            Some("A")
        ));
        assert!(should_record_article_version(
            1,
            1,
            Some("Live"),
            Some("Live"),
            Some("Old"),
            Some("New")
        ));
        assert!(should_record_article_version(
            1,
            0,
            Some("Live"),
            Some("Live"),
            Some("A"),
            Some("A")
        ));
        assert!(!should_record_article_version(
            1,
            1,
            Some("Live"),
            Some("Live"),
            Some("Same"),
            Some("Same")
        ));
        assert!(!should_record_article_version(
            0,
            0,
            Some("Draft 1"),
            Some("Draft 2"),
            Some("A"),
            Some("B")
        ));
    }

    #[test]
    fn portal_footer_validation() {
        assert!(is_valid_footer_url("https://docs.example.com/guide"));
        assert!(is_valid_footer_url("http://example.com"));
        assert!(!is_valid_footer_url("javascript:alert(1)"));
        assert!(!is_valid_footer_url("https:///bad"));
        assert!(!is_valid_footer_url("https://example.com/with space"));

        let valid = json!({
            "footer_text": "Support hours 9-5",
            "footer_columns": [
                { "name": "Resources", "links": [{ "label": "Docs", "url": "https://docs.example.com" }] }
            ]
        });
        assert!(validate_portal_footer_config(&valid).is_ok());

        let too_many_cols = json!({
            "footer_columns": [
                { "links": [] }, { "links": [] }, { "links": [] }, { "links": [] }, { "links": [] }
            ]
        });
        assert!(validate_portal_footer_config(&too_many_cols).is_err());

        let bad_link = json!({
            "footer_columns": [{ "links": [{ "label": "XSS", "url": "javascript:alert(1)" }] }]
        });
        assert!(validate_portal_footer_config(&bad_link).is_err());

        let blank_label = json!({
            "footer_columns": [{ "links": [{ "label": "   ", "url": "https://example.com" }] }]
        });
        assert!(validate_portal_footer_config(&blank_label).is_err());
    }

    #[test]
    fn portal_access_token_and_return_path() {
        assert_eq!(
            safe_return_path("docs", Some("/hc/docs/en/articles")),
            "/hc/docs/en/articles"
        );
        assert_eq!(
            safe_return_path("docs", Some("https://evil.com")),
            "/hc/docs"
        );
        assert_eq!(safe_return_path("docs", Some("/hc/other/en")), "/hc/docs");

        assert!(validate_portal_visibility(&json!({"visibility": "public"})).is_ok());
        assert!(
            validate_portal_visibility(&json!({"visibility": "private_with_password"})).is_ok()
        );
        assert!(validate_portal_visibility(&json!({"visibility": "bogus"})).is_err());

        let portal = json!({
            "id": 7,
            "password_digest": "$argon2id$v=19$m=19456,t=2,p=1$salt1$hash_value_1",
            "config": { "visibility": "private_with_password" }
        });
        let now_ts = chrono::Utc::now().timestamp();
        let salt = portal_password_salt(&portal).unwrap();
        let tok = sign_portal_access_token(7, salt, now_ts);
        assert!(verify_portal_access_token(&portal, &tok, now_ts + 100));
        assert!(!verify_portal_access_token(
            &portal,
            &tok,
            now_ts + PORTAL_ACCESS_TTL_SECS
        ));

        // Password change rotates trailing salt and invalidates earlier token.
        let rotated = json!({
            "id": 7,
            "password_digest": "$argon2id$v=19$m=19456,t=2,p=1$salt2$hash_value_2",
            "config": { "visibility": "private_with_password" }
        });
        assert!(!verify_portal_access_token(&rotated, &tok, now_ts + 100));
    }
}
