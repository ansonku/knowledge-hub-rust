//! `km-rust backup …`：在主機上備份。對應 `manage.py backup`，輸出的文字和結束碼相同，start.sh 才能照常使用。

use std::fmt::Display;

use chrono::{DateTime, Local, Utc};
use serde_json::json;

use crate::{
    App,
    backup_store::{self as store, Failure, Source},
    backup_worker::{Job, execute},
    backups::{Record, add_job, human, short},
};

const USAGE: &str = "用法：km-rust backup <動作>
  create [--source command|pre_restore|pre_reset] [--protect 名稱]   現在備份
  space                      空間不夠備份時結束碼是 4
  list                       所有備份，新的在前面
  info 名稱                   一份備份的內容
  delete 名稱                 刪除一份備份
  check 名稱                  備份損壞時結束碼是 1，比程式新時是 3
  adopt 名稱 [--file 檔名]     登記匯入的備份";

/// 失敗的說明和結束碼。
struct Stop(String, i32);

impl From<Failure> for Stop {
    fn from(failure: Failure) -> Stop {
        Stop(failure.text().into(), 1)
    }
}

impl From<sqlx::Error> for Stop {
    fn from(error: sqlx::Error) -> Stop {
        Stop(error.to_string(), 1)
    }
}

fn when(at: DateTime<Utc>) -> String {
    at.with_timezone(&Local).format("%Y-%m-%d %H:%M").to_string()
}

/// 在終端機占兩格的字。
fn is_wide(letter: char) -> bool {
    matches!(u32::from(letter), 0x1100..=0x115F | 0x2E80..=0x303E | 0x3041..=0xA4CF | 0xAC00..=0xD7A3 | 0xF900..=0xFAFF | 0xFE30..=0xFE6F
        | 0xFF00..=0xFF60 | 0xFFE0..=0xFFE6 | 0x1F300..=0x1F64F | 0x1F900..=0x1F9FF | 0x20000..=0x3FFFD)
}

fn pad(text: &str, width: usize, right: bool) -> String {
    let used: usize = text.chars().map(|letter| if is_wide(letter) { 2 } else { 1 }).sum();
    let space = " ".repeat(width.saturating_sub(used));
    if right { format!("{space}{text}") } else { format!("{text}{space}") }
}

fn row(cells: [&str; 6]) {
    const COLUMNS: [(usize, bool); 6] = [(30, false), (12, false), (9, false), (10, true), (24, true), (12, true)];
    let cells: Vec<String> = cells.iter().zip(COLUMNS).map(|(cell, (width, right))| pad(cell, width, right)).collect();
    println!("{}", cells.join("  ").trim_end());
}

/// 執行指令，回傳結束碼。
pub async fn run(app: &App, arguments: &[String]) -> i32 {
    let Some((action, name, option)) = parse(arguments) else {
        eprintln!("{USAGE}");
        return 2;
    };
    match act(app, action, name, option).await {
        Ok(()) => 0,
        Err(Stop(text, code)) => {
            eprintln!("CommandError: {text}");
            code
        }
    }
}

/// 動作、名稱（create 是來源）和選項的值。
fn parse(arguments: &[String]) -> Option<(&str, &str, &str)> {
    let (action, rest) = arguments.split_first()?;
    let (mut names, mut source, mut option) = (Vec::new(), "command", "");
    let mut rest = rest.iter().map(String::as_str);
    while let Some(word) = rest.next() {
        let (flag, value) = word.split_once('=').map_or((word, None), |(flag, value)| (flag, Some(value)));
        match (action.as_str(), flag) {
            ("create", "--source") => source = value.or_else(|| rest.next())?,
            ("create", "--protect") | ("adopt", "--file") => option = value.or_else(|| rest.next())?,
            _ if word.starts_with('-') => return None,
            _ => names.push(word),
        }
    }
    match (action.as_str(), names.as_slice()) {
        ("create", []) if ["command", "pre_restore", "pre_reset"].contains(&source) => Some((action, source, option)),
        ("list" | "space", []) => Some((action, "", "")),
        ("info" | "delete" | "check" | "adopt", [name]) => Some((action, name, option)),
        _ => None,
    }
}

async fn act(app: &App, action: &str, name: &str, option: &str) -> Result<(), Stop> {
    match action {
        "create" => create(app, name, option).await,
        "list" => list(app).await,
        "space" => {
            std::fs::create_dir_all(&app.config.backups).map_err(Failure::from)?;
            let (free, need) = store::space(app).await?;
            println!("磁碟剩餘 {}，備份至少需要 {}", human(free), human(need));
            if free < need { Err(Stop("空間不夠備份。".into(), 4)) } else { Ok(()) }
        }
        "info" => info(app, name).await,
        "delete" => {
            store::path_of(app, name)?;
            job(app, "delete", "command", name, "").await?;
            println!("已刪除 {name}");
            Ok(())
        }
        "adopt" => {
            store::mark_imported(app, name, option)?;
            store::refresh(app).await?;
            println!("已登記 {name} 為匯入的備份");
            Ok(())
        }
        _ => check(app, name).await,
    }
}

/// 不排隊，直接在這裡做。
async fn job(app: &App, kind: &str, source: &str, name: &str, protect: &str) -> Result<Job, Stop> {
    let id = add_job(&mut *app.pool.acquire().await?, None, kind, source, "running", name, json!({})).await?;
    let mut job = Job::load(app, id).await?;
    let say = |text: &dyn Display| println!("==> {text}");
    execute(app, &mut job, say, protect).await?.map_err(|error| Stop(error, 1))?;
    Ok(job)
}

async fn create(app: &App, source: &str, protect: &str) -> Result<(), Stop> {
    let made = job(app, "create", source, "", protect).await?;
    let record = Record::find(&app.pool, &made.name).await.map_err(|_| Stop("找不到剛建立的備份。".into(), 1))?;
    println!("完成：{}", made.name);
    let (database, files, frees) = (human(record.db_bytes), human(record.file_bytes), human(record.frees_bytes));
    println!("    資料庫 {database}，{} 個檔案（{files}），刪除可釋出 {frees}", record.file_count);
    Ok(())
}

async fn list(app: &App) -> Result<(), Stop> {
    store::refresh(app).await?;
    let records = Record::all(&app.pool).await?;
    if records.is_empty() {
        println!("還沒有任何備份。");
    } else {
        row(["名稱", "建立方式", "版本", "資料庫", "檔案", "刪除可釋出"]);
        for record in &records {
            let made = if record.imported_at.is_some() { "匯入" } else { Source::label(&record.source) };
            let revision = if record.revision.is_empty() { "-".into() } else { short(&record.revision) };
            let files = format!("{} 個，{}", record.file_count, human(record.file_bytes));
            row([&record.name, made, &revision, &human(record.db_bytes), &files, &human(record.frees_bytes)]);
        }
        if records.iter().any(|record| record.imported_at.is_some()) {
            println!("匯入的備份不算在保留份數裡，也不會自動刪除；不需要時用 sudo ./start.sh backup-delete <名稱> 刪除。");
        }
    }
    let (used, total, free): (i64, Option<i64>, Option<i64>) =
        sqlx::query_as("SELECT used_bytes, disk_total_bytes, disk_free_bytes FROM backups_backupstate WHERE id = 1")
            .fetch_one(&app.pool)
            .await?;
    let disk = match (free, total) {
        (Some(free), Some(total)) => format!("，磁碟剩餘 {} / 共 {}", human(free), human(total)),
        _ => String::new(),
    };
    println!("\n備份合計占用 {}{disk}", human(used));
    Ok(())
}

async fn info(app: &App, name: &str) -> Result<(), Stop> {
    store::path_of(app, name)?;
    store::refresh(app).await?;
    let Ok(record) = Record::find(&app.pool, name).await else {
        return Err(Stop(format!("{name} 的 manifest.json 不存在或無法讀取。"), 1));
    };
    let or = |text: &str, other: &str| if text.is_empty() { other.to_string() } else { text.to_string() };
    let actor = if record.actor.is_empty() { String::new() } else { format!("（{}）", record.actor) };
    println!("名稱：      {}", record.name);
    println!("建立時間：  {}", when(record.created_at));
    println!("建立方式：  {}{actor}", Source::label(&record.source));
    if let Some(at) = record.imported_at {
        println!("匯入：      {}，從 {}；不會自動刪除", when(at), or(&record.imported_from, "未知的檔案"));
    }
    println!("程式版本：  {}（HUB_VERSION={}）", or(&record.revision, "未知"), or(&record.hub_version, "未知"));
    println!("資料庫：    {}", human(record.db_bytes));
    println!("檔案：      {} 個，{}", record.file_count, human(record.file_bytes));
    println!("刪除可釋出：{}", human(record.frees_bytes));
    Ok(())
}

async fn check(app: &App, name: &str) -> Result<(), Stop> {
    let checked = store::check(app, name).await?;
    checked.problems.iter().for_each(|problem| eprintln!("!! {problem}"));
    if !checked.problems.is_empty() {
        return Err(Stop(format!("{name} 不完整，不能用來還原。"), 1));
    }
    if !checked.newer.is_empty() {
        eprintln!("!! 這份備份比目前的程式新，它有目前程式沒有的資料庫遷移：{}", checked.newer.join(", "));
        let manifest = store::read_manifest(&store::path_of(app, name)?).unwrap_or_default();
        let revision: String = manifest["revision"].as_str().unwrap_or("").chars().take(12).collect();
        let version = if revision.is_empty() { "備份時的版本".into() } else { format!("sha-{revision}") };
        return Err(Stop(format!("先把 .env 的 HUB_VERSION 改成 {version} 並執行 sudo ./start.sh，再還原。"), 3));
    }
    if !checked.older.is_empty() {
        eprintln!("!! 這份備份比目前的程式舊，缺少這些資料庫遷移：{}", checked.older.join(", "));
        return Err(Stop("Rust 版不會更新資料庫結構，請用 Django 版還原。".into(), 1));
    }
    println!("{name} 完整，可以還原。");
    Ok(())
}
