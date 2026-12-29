//! 自動備份。對應 backups/schedule.py，由備份服務每幾秒檢查一次。
//!
//! 主機關機時錯過的時間，服務回來後補做一次。和上次的備份相比沒有變動就不做，管理中心會說明。

use chrono::{DateTime, Datelike, Days, Duration, FixedOffset, Local, NaiveDateTime, TimeZone};
use serde_json::json;

use crate::{
    App,
    backup_store::{self as store, Outcome},
    backups::{Schedule, add_job, lock_state},
};

const RETRIES: i16 = 3;

/// 主機時間的某個時刻。時鐘往前調而跳過的時刻，用調整之前的時差。
fn on_host_clock(at: NaiveDateTime) -> DateTime<FixedOffset> {
    let found = Local.from_local_datetime(&at).earliest().map(|at| at.fixed_offset());
    found.unwrap_or_else(|| {
        let before = Local.from_utc_datetime(&(at - Duration::days(1))).fixed_offset();
        before.offset().from_local_datetime(&at).single().unwrap_or(before)
    })
}

/// `moment` 當時或之前最近一次排定的時間；`after` 時是之後的第一次。
fn slot(row: &Schedule, moment: DateTime<FixedOffset>, after: bool) -> DateTime<FixedOffset> {
    let mut day = moment.date_naive();
    for _ in 0..64 {
        let fits = match row.every.as_str() {
            "week" => day.weekday().num_days_from_monday() == row.weekday as u32,
            "month" => day.day() == row.day as u32,
            _ => true,
        };
        let at = on_host_clock(day.and_time(row.time));
        if fits && (at > moment) == after {
            return at;
        }
        day = if after { day + Days::new(1) } else { day - Days::new(1) };
    }
    moment
}

/// 網站和最新的備份完全一樣時，回傳那份備份的名稱。匯入的不算。
async fn unchanged(app: &App) -> Outcome<Option<String>> {
    let folder = &app.config.backups;
    let Some(name) = store::names(app, "full").into_iter().find(|name| store::read_imported(&folder.join(name)).is_none()) else {
        return Ok(None);
    };
    let manifest = store::read_manifest(&folder.join(&name)).unwrap_or_default();
    let Some(contents) = manifest["fingerprint"].as_str().filter(|contents| !contents.is_empty()) else { return Ok(None) };
    Ok((store::fingerprint(app).await? == contents).then_some(name))
}

/// 管理員減少了保留份數，也同意刪除多出來的。
///
/// 不能只看「超過份數」：還原之後的份數是備份當時的，那不是刪除備份的理由。
async fn prune_asked(app: &App) -> Outcome<()> {
    let is_asked: Option<bool> =
        sqlx::query_scalar("SELECT prune_now FROM backups_backupschedule WHERE id = 1").fetch_optional(&app.pool).await?;
    if is_asked != Some(true) {
        return Ok(());
    }
    let Some(_held) = store::try_hold(app)? else { return Ok(()) };
    store::prune(app, "full", "", true).await?;
    store::refresh(app).await?;
    sqlx::query("UPDATE backups_backupschedule SET prune_now = false WHERE id = 1").execute(&app.pool).await?;
    println!("已刪除超過保留份數的自動備份");
    Ok(())
}

/// 時間到了就排一個備份工作。
pub async fn tick(app: &App) -> Outcome<()> {
    let now = store::now();
    prune_asked(app).await?;
    let mut db = app.pool.begin().await?;
    let mut row = Schedule::lock(&mut db).await?;
    let handled = *row.handled_until.get_or_insert(now.to_utc());
    let offset = (now.offset().local_minus_utc() / 60) as i16;
    if row.next_run_at.is_none() || row.utc_offset_minutes != Some(offset) {
        (row.next_run_at, row.utc_offset_minutes) = (Some(slot(&row, now, true).to_utc()), Some(offset));
    }
    let is_due = row.enabled && (slot(&row, now, false) > handled || row.retry_at.is_some_and(|at| at <= now));
    row.save(&mut db).await?;
    db.commit().await?;
    if !is_due {
        return Ok(());
    }
    let same = unchanged(app).await?;
    let mut db = app.pool.begin().await?;
    // 和管理中心排工作用同一個鎖，一次只有一件工作。
    lock_state(&mut db).await?;
    let is_busy: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM backups_backupjob WHERE status IN ('queued', 'running'))")
        .fetch_one(&mut *db)
        .await?;
    let mut row = Schedule::lock(&mut db).await?;
    if is_busy || !row.enabled {
        return Ok(());
    }
    let latest = slot(&row, now, false).to_utc();
    if latest > row.handled_until.unwrap_or(now.to_utc()) {
        (row.handled_until, row.retries) = (Some(latest), 0);
    }
    (row.retry_at, row.next_run_at) = (None, Some(slot(&row, now, true).to_utc()));
    if let Some(same) = &same {
        (row.last_run_at, row.last_ok_at) = (Some(now.to_utc()), Some(now.to_utc()));
        (row.last_outcome, row.last_name, row.retries) = ("unchanged".into(), same.clone(), 0);
    }
    row.save(&mut db).await?;
    if same.is_none() {
        add_job(&mut db, None, "create", "schedule", "queued", "", json!({})).await?;
    }
    db.commit().await?;
    match same {
        Some(same) => println!("自動備份：內容和 {same} 相同，這次略過"),
        None => println!("自動備份：時間到了"),
    }
    Ok(())
}

/// 自動備份的結果。失敗的一小時後再試，最多三次。
pub async fn finished(app: &App, name: &str, is_done: bool) -> Outcome<()> {
    let now = store::now().to_utc();
    let mut db = app.pool.begin().await?;
    let mut row = Schedule::lock(&mut db).await?;
    (row.last_run_at, row.last_name, row.retry_at) = (Some(now), name.into(), None);
    if is_done {
        (row.last_outcome, row.last_ok_at, row.retries) = ("done".into(), Some(now), 0);
    } else {
        row.last_outcome = "failed".into();
        if row.enabled && row.retries < RETRIES {
            (row.retries, row.retry_at) = (row.retries + 1, Some(now + Duration::hours(1)));
        }
    }
    row.save(&mut db).await?;
    Ok(db.commit().await?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveTime;

    fn row(every: &str) -> Schedule {
        Schedule {
            enabled: true,
            every: every.into(),
            weekday: 6,
            day: 1,
            time: NaiveTime::from_hms_opt(3, 0, 0).unwrap(),
            keep: 3,
            prune_now: false,
            handled_until: None,
            next_run_at: None,
            utc_offset_minutes: None,
            retries: 0,
            retry_at: None,
            last_run_at: None,
            last_outcome: String::new(),
            last_name: String::new(),
            last_ok_at: None,
        }
    }

    #[test]
    fn the_time_before_and_after() {
        let moment = |text: &str| on_host_clock(NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M").unwrap());
        let now = moment("2026-12-29 03:00"); // 星期二
        for (every, before, after) in [
            ("day", "2026-12-29 03:00", "2026-12-30 03:00"),
            ("week", "2026-12-27 03:00", "2027-01-03 03:00"),
            ("month", "2026-12-01 03:00", "2027-01-01 03:00"),
        ] {
            assert_eq!(slot(&row(every), now, false), moment(before), "{every}");
            assert_eq!(slot(&row(every), now, true), moment(after), "{every}");
        }
    }
}
