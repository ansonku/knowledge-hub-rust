//! 管理中心：關於、開始使用和操作紀錄。對應 hub/onboarding.py 與 hub/audit.py。

use std::collections::HashMap;

use axum::extract::State;
use chrono::{DateTime, Utc};
use serde_json::{Map, Value, json};
use sqlx::{FromRow, Postgres, QueryBuilder, types::Json};
use uuid::Uuid;

use crate::{
    App,
    input::Input,
    setup,
    visit::Visit,
    web::{self, Answer},
};

/// 這個軟體、開發者和條款，以及誰在什麼時候同意了哪一版條款。
pub async fn about(State(app): State<App>) -> Answer {
    let accepted: Vec<(Option<String>, DateTime<Utc>, Json<Value>)> = sqlx::query_as(
        "SELECT coalesce(nullif(p.display_name, ''), p.username), a.created_at, a.metadata FROM users_auditlog a
         LEFT JOIN users_user p ON p.id = coalesce(a.actor_id, a.target_id) WHERE a.action = 'admin_bootstrapped' ORDER BY a.created_at",
    )
    .fetch_all(&app.pool)
    .await?;
    let mut body = setup::about();
    body["accepted"] = accepted
        .into_iter()
        .map(|(by, at, Json(details))| {
            let via = details.get("via").cloned().unwrap_or(json!("command"));
            json!({ "by": by, "at": web::time(at), "via": via, "terms_version": details.get("terms_version") })
        })
        .collect();
    web::ok(body)
}

/// 新網站還沒做的事，從現有的資料看出來。
pub async fn getting_started(State(app): State<App>, visit: Visit) -> Answer {
    let (members, collections, documents, mfa): (bool, bool, bool, bool) = sqlx::query_as(
        "SELECT EXISTS (SELECT 1 FROM users_user WHERE id <> $1), EXISTS (SELECT 1 FROM documents_category),
            EXISTS (SELECT 1 FROM documents_document WHERE NOT is_trashed), EXISTS (SELECT 1 FROM mfa_authenticator WHERE user_id = $1)",
    )
    .bind(visit.member()?.id)
    .fetch_one(&app.pool)
    .await?;
    let done = 1 + [members, collections, documents, mfa].into_iter().filter(|done| *done).count();
    let tasks = json!({ "admin": true, "members": members, "collections": collections, "documents": documents, "mfa": mfa });
    web::ok(json!({ "tasks": tasks, "done": done, "total": 5 }))
}

// ---- 操作紀錄 ------------------------------------------------------------------------------

const PAGE_SIZE: i64 = 50;
const CATEGORIES: [&str; 6] = ["account", "signin", "document", "publish", "trash", "deletion"];
const SIGNIN: &str = "('login', 'logout')";
/// 帳號紀錄只送出這些細節，其他的都不顯示。
const SHOWN: [&str; 16] = [
    "reason",
    "role",
    "old_role",
    "identity_verified",
    "maintenance",
    "gallery",
    "backup",
    "error",
    "comments",
    "comment_settings",
    "backup_schedule",
    "mistakes",
    "linkbooks",
    "link_connection",
    "clipper",
    "clip_connection",
];

fn category_of(source: &str, action: &str) -> &'static str {
    match (source, action) {
        ("deletion", _) | (_, "version_deleted") => "deletion",
        ("account", "login" | "logout") => "signin",
        ("account", _) => "account",
        (_, "published" | "withdrawn" | "featured" | "unfeatured") => "publish",
        (_, "trashed" | "restored") => "trash",
        _ => "document",
    }
}

#[derive(FromRow)]
struct Entry {
    source: String,
    key: String,
    action: String,
    created_at: DateTime<Utc>,
    actor: Option<Uuid>,
    target: Option<Uuid>,
    document: Option<Uuid>,
    title: Option<String>,
    detail: Option<Json<Value>>,
    version: Option<i32>,
}

/// 帳號、文件和永久刪除的紀錄合在一起，新的在前面。
pub async fn audit_feed(State(app): State<App>, visit: Visit) -> Answer {
    let query = Input::query(&visit.query());
    let mut fields = query.fields();
    let zone = app.config.time_zone;
    let category = fields.choice("category", &CATEGORIES, false, false);
    let (actor, member) = (fields.id("actor", false), fields.id("member", false));
    let (since, until) = (fields.time("since", zone), fields.time("until", zone));
    let page = fields.number("page", Some((1, 200)), true).unwrap_or(1);
    // 登入很頻繁，沒有篩選時可以不看。
    let signins = fields.flag("signins", false).unwrap_or(true);
    fields.done()?;
    let category = category.as_deref();

    let mut sql = QueryBuilder::<Postgres>::new("SELECT * FROM (");
    let bounded = |sql: &mut QueryBuilder<Postgres>| {
        if let Some(actor) = actor {
            sql.push(" AND r.actor_id = ").push_bind(actor);
        }
        if let Some(since) = since {
            sql.push(" AND r.created_at >= ").push_bind(since);
        }
        if let Some(until) = until {
            sql.push(" AND r.created_at < ").push_bind(until);
        }
    };
    let mut parts = 0;
    if matches!(category, None | Some("account" | "signin")) {
        sql.push(
            "SELECT 'account' AS source, r.id::varchar AS key, r.action, r.created_at, r.actor_id AS actor, r.target_id AS target,
                NULL::uuid AS document, NULL::varchar AS title, r.metadata AS detail, NULL::integer AS version FROM users_auditlog r WHERE true",
        );
        match category {
            Some("signin") => drop(sql.push(format!(" AND r.action IN {SIGNIN}"))),
            Some(_) => drop(sql.push(format!(" AND r.action NOT IN {SIGNIN}"))),
            None if !signins => drop(sql.push(format!(" AND r.action NOT IN {SIGNIN}"))),
            None => {}
        }
        if let Some(member) = member {
            sql.push(" AND r.target_id = ").push_bind(member);
        }
        bounded(&mut sql);
        parts += 1;
    }
    // 指定成員時只看和這個人的帳號有關的。
    if member.is_none() {
        let which = match category {
            None => Some("true"),
            Some("document") => {
                Some("r.action NOT IN ('published', 'withdrawn', 'featured', 'unfeatured', 'trashed', 'restored', 'version_deleted')")
            }
            Some("publish") => Some("r.action IN ('published', 'withdrawn', 'featured', 'unfeatured')"),
            Some("trash") => Some("r.action IN ('trashed', 'restored')"),
            Some("deletion") => Some("r.action = 'version_deleted'"),
            Some(_) => None,
        };
        if let Some(which) = which {
            sql.push(if parts > 0 { " UNION ALL " } else { "" });
            sql.push(
                "SELECT 'activity' AS source, r.id::varchar AS key, r.action, r.created_at, r.actor_id AS actor, NULL::uuid AS target,
                    r.document_id AS document, d.title, r.detail, r.version_number AS version
                 FROM documents_documentactivity r JOIN documents_document d ON d.id = r.document_id WHERE ",
            );
            sql.push(which);
            bounded(&mut sql);
            parts += 1;
        }
        if matches!(category, None | Some("deletion")) {
            sql.push(if parts > 0 { " UNION ALL " } else { "" });
            sql.push(
                "SELECT 'deletion' AS source, r.id::varchar AS key, r.action, r.created_at, r.actor_id AS actor, NULL::uuid AS target,
                    r.document_id AS document, r.title, jsonb_build_object('version_count', r.version_count) AS detail, NULL::integer AS version
                 FROM documents_documenttrashaudit r WHERE r.action = 'permanent'",
            );
            bounded(&mut sql);
            parts += 1;
        }
    }
    if parts == 0 {
        // 成員只有帳號紀錄。Django 版在這裡會出錯（500）。
        return web::ok(json!({ "page": page, "has_more": false, "results": [] }));
    }
    sql.push(") AS found ORDER BY created_at DESC, key DESC OFFSET ").push_bind((page - 1) * PAGE_SIZE);
    sql.push(" LIMIT ").push_bind(PAGE_SIZE + 1);
    let mut rows: Vec<Entry> = sql.build_query_as().fetch_all(&app.pool).await?;
    let more = rows.len() as i64 > PAGE_SIZE;
    rows.truncate(PAGE_SIZE as usize);

    let ids: Vec<Uuid> = rows.iter().flat_map(|row| [row.actor, row.target]).flatten().collect();
    let people: HashMap<Uuid, String> =
        sqlx::query_as::<_, (Uuid, String)>("SELECT id, coalesce(nullif(display_name, ''), username) FROM users_user WHERE id = ANY($1)")
            .bind(ids)
            .fetch_all(&app.pool)
            .await?
            .into_iter()
            .collect();
    let person = |id: Option<Uuid>| id.and_then(|id| people.get(&id).map(|name| json!({ "id": id, "name": name })));
    let results: Vec<Value> = rows
        .into_iter()
        .map(|row| {
            let mut detail = row.detail.map_or(json!({}), |detail| detail.0);
            if row.source == "account" {
                detail = SHOWN.iter().filter_map(|&name| Some((name.to_string(), detail.get(name)?.clone()))).collect::<Map<_, _>>().into();
            }
            let deleted = row.source == "deletion";
            json!({
                "id": format!("{}:{}", row.source, row.key), "category": category_of(&row.source, &row.action), "action": row.action,
                "created_at": web::time(row.created_at), "actor": person(row.actor), "member": person(row.target),
                "document": row.document.map(|id| json!({ "id": id, "title": row.title, "deleted": deleted })),
                "version_number": row.version, "detail": detail,
            })
        })
        .collect();
    web::ok(json!({ "page": page, "has_more": more, "results": results }))
}
