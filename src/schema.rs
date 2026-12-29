//! 資料庫結構：全新的資料庫建立結構，較舊的補上缺少的遷移。對應 Django 的 migrate 和 createcachetable。
//!
//! 每個遷移的 SQL 由 scripts/save-upgrades.sh 從 Django 產生，並同樣記在 django_migrations，所以兩個版本可以輪流使用同一個資料庫。

use std::{collections::BTreeSet, sync::LazyLock};

use sqlx::{AssertSqlSafe, Connection, PgConnection};

use crate::{
    App,
    backup_store::{Failure, INITIAL, Outcome, told},
    restore,
};

const UPGRADES: &str = include_str!("../upgrades.sql");

/// 更新用的遷移，照執行的順序：（app、名稱、SQL）。
static STEPS: LazyLock<Vec<(&str, &str, &str)>> = LazyLock::new(|| {
    let steps = UPGRADES.split("-- 遷移 ").skip(1);
    steps
        .filter_map(|step| {
            let (name, sql) = step.split_once('\n')?;
            let (app, name) = name.split_once('.')?;
            Some((app, name, sql))
        })
        .collect()
});

/// 全新資料庫裡一個表的內容。
fn initial_rows(table: &str) -> impl Iterator<Item = Vec<&'static str>> {
    let start = format!("COPY public.{table} ");
    let rows = INITIAL.lines().skip_while(move |line| !line.starts_with(&start)).skip(1);
    rows.take_while(|line| *line != "\\.").map(|line| line.split('\t').collect())
}

/// 這個程式認得的所有遷移，格式是 `app.名稱`。
pub static MIGRATIONS: LazyLock<BTreeSet<String>> =
    LazyLock::new(|| initial_rows("django_migrations").filter_map(|row| Some(format!("{}.{}", row.get(1)?, row.get(2)?))).collect());

/// 缺少的遷移裡，太舊而沒有辦法補上的。
pub fn too_old(missing: &BTreeSet<String>) -> Vec<String> {
    let known: BTreeSet<String> = STEPS.iter().map(|(app, name, _)| format!("{app}.{name}")).collect();
    missing.difference(&known).cloned().collect()
}

async fn is_empty(db: &mut PgConnection) -> sqlx::Result<bool> {
    sqlx::query_scalar("SELECT NOT EXISTS (SELECT 1 FROM pg_tables WHERE schemaname = 'public')").fetch_one(db).await
}

/// 讓資料庫的結構符合這個程式，回傳做了什麼。可以重複執行；同時啟動好幾個程式時，其他的會等。
pub async fn prepare(app: &App) -> Outcome<Vec<String>> {
    // 用自己的連線，中途失敗時鎖會跟著連線一起放開。
    let mut db = PgConnection::connect(&app.config.database_url).await?;
    sqlx::query("SELECT pg_advisory_lock(hashtext('knowledge-hub:migrate'))").execute(&mut db).await?;
    if is_empty(&mut db).await? {
        restore::import_new(app).await?;
        return Ok(vec!["建立全新的資料庫".into()]);
    }
    let done = upgrade(&mut db).await?;
    db.close().await?;
    Ok(done)
}

async fn upgrade(db: &mut PgConnection) -> Outcome<Vec<String>> {
    let has_history: bool = sqlx::query_scalar("SELECT to_regclass('public.django_migrations') IS NOT NULL").fetch_one(&mut *db).await?;
    if !has_history {
        return told("這個資料庫裡有其他程式的資料，沒有變更任何內容。");
    }
    let held: Vec<String> = sqlx::query_scalar("SELECT app || '.' || name FROM django_migrations").fetch_all(&mut *db).await?;
    let missing: BTreeSet<String> = MIGRATIONS.difference(&held.into_iter().collect()).cloned().collect();
    let old = too_old(&missing);
    if !old.is_empty() {
        return told(format!("資料庫太舊，請先用 Django 版更新一次。缺少：{}", old.join(", ")));
    }
    let mut done = Vec::new();
    for (app, name, sql) in STEPS.iter().filter(|(app, name, _)| missing.contains(&format!("{app}.{name}"))) {
        // 每個遷移一個交易：失敗時停在上一個完成的地方，下次從這裡繼續。
        let mut step = db.begin().await?;
        let broken = |error: sqlx::Error| Failure::Broken(format!("更新資料庫的 {app}.{name} 失敗：{error}"));
        sqlx::raw_sql(AssertSqlSafe(*sql)).execute(&mut *step).await.map_err(broken)?;
        sqlx::query("INSERT INTO django_migrations (app, name, applied) VALUES ($1, $2, now())")
            .bind(app)
            .bind(name)
            .execute(&mut *step)
            .await?;
        step.commit().await.map_err(broken)?;
        done.push(format!("{app}.{name}"));
    }
    if !done.is_empty() {
        complete_types(db).await?;
    }
    // 次數限制用的表不屬於任何遷移，匯出的備份裡也可能沒有。
    sqlx::raw_sql(
        "CREATE TABLE IF NOT EXISTS hub_security_cache (cache_key varchar(255) NOT NULL PRIMARY KEY, value text NOT NULL, expires timestamptz NOT NULL);
         CREATE INDEX IF NOT EXISTS hub_security_cache_expires ON hub_security_cache (expires);",
    )
    .execute(&mut *db)
    .await?;
    Ok(done)
}

/// Django 更新之後會補上新資料表的類型和權限。Rust 版用不到，補上才能和 Django 版輪流使用。
async fn complete_types(db: &mut PgConnection) -> sqlx::Result<()> {
    let types: Vec<_> = initial_rows("django_content_type").collect();
    let column = |rows: &[Vec<&str>], at: usize| -> Vec<String> { rows.iter().map(|row| row[at].to_string()).collect() };
    sqlx::query("INSERT INTO django_content_type (app_label, model) SELECT * FROM unnest($1::text[], $2::text[]) ON CONFLICT DO NOTHING")
        .bind(column(&types, 1))
        .bind(column(&types, 2))
        .execute(&mut *db)
        .await?;
    let permissions: Vec<_> = initial_rows("auth_permission").collect();
    let of = |id: &str| types.iter().find(|row| row[0] == id).map_or(["", ""], |row| [row[1], row[2]]);
    let owners: Vec<[&str; 2]> = permissions.iter().map(|row| of(row[2])).collect();
    sqlx::query(
        "INSERT INTO auth_permission (name, codename, content_type_id)
         SELECT p.name, p.code, t.id FROM unnest($1::text[], $2::text[], $3::text[], $4::text[]) p (name, code, app, model)
         JOIN django_content_type t ON t.app_label = p.app AND t.model = p.model ON CONFLICT DO NOTHING",
    )
    .bind(column(&permissions, 1))
    .bind(column(&permissions, 3))
    .bind(owners.iter().map(|owner| owner[0].to_string()).collect::<Vec<_>>())
    .bind(owners.iter().map(|owner| owner[1].to_string()).collect::<Vec<_>>())
    .execute(db)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upgrades_match_the_known_migrations() {
        assert!(MIGRATIONS.len() > 50 && MIGRATIONS.contains("backups.0001_initial"));
        assert!(STEPS.iter().all(|(app, name, _)| MIGRATIONS.contains(&format!("{app}.{name}"))));
        assert!(!UPGRADES.contains("CANNOT BE WRITTEN"));
        let set = |names: &[&str]| names.iter().map(|name| name.to_string()).collect();
        assert!(too_old(&set(&["documents.0034_link_books"])).is_empty());
        assert_eq!(too_old(&set(&["documents.0001_initial", "documents.0034_link_books"])), ["documents.0001_initial"]);
    }
}
