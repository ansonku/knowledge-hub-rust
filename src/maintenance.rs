//! 還原或重設進行中，所有網址都換成維護頁。對應 backups/maintenance.py。

use axum::{
    Json,
    extract::State,
    http::StatusCode,
    response::{Html, IntoResponse, Response},
};
use minijinja::context;
use serde_json::{Value, json};

use crate::{
    App, pages,
    shared_state::{self, LAST_OPERATION, MAINTENANCE},
    web::redirect,
};

const RESTORE: [(&str, &str); 5] = [
    ("check", "檢查備份"),
    ("backup", "備份目前的狀態"),
    ("database", "還原資料庫"),
    ("files", "換回文件與影片"),
    ("migrate", "更新資料庫結構並檢查"),
];
const RESET: [(&str, &str); 4] =
    [("backup", "備份目前的狀態"), ("database", "清空資料庫"), ("files", "清空文件與影片"), ("migrate", "建立新的資料庫結構")];

/// 健康檢查要照常回應，Docker 才不會在還原到一半時重新啟動網站。
pub fn block(app: &App, path: &str) -> Option<Response> {
    const OPEN: [&str; 5] = ["/api/health", "/api/maintenance", "/maintenance/", "/assets/", "/favicon"];
    if OPEN.iter().any(|open| path.starts_with(open)) || !app.config.state.join(MAINTENANCE).exists() {
        return None;
    }
    if path.starts_with("/api/") {
        let body = json!({ "detail": "網站正在維護，請稍後再試。", "maintenance": true });
        return Some((StatusCode::SERVICE_UNAVAILABLE, Json(body)).into_response());
    }
    Some(redirect("/maintenance/"))
}

/// 進行到哪一步，不透露名稱、路徑和錯誤。結束後給完成的時間，太快而沒看到過程的頁面才知道已經結束。
fn progress(app: &App) -> Value {
    let Some(flag) = shared_state::read(app, MAINTENANCE) else {
        let last = shared_state::read(app, LAST_OPERATION).unwrap_or_default();
        return json!({ "active": false, "finished_at": last["finished_at"] });
    };
    let operation = flag["operation"].as_str().unwrap_or("restore");
    let (title, steps): (&str, &[(&str, &str)]) = match operation {
        "restore" => ("正在還原資料", &RESTORE),
        "reset" => ("正在重設網站", &RESET),
        _ => ("網站維護中", &[]),
    };
    let reached = steps.iter().position(|(key, _)| flag["step"] == *key);
    let state = |at: usize| match reached {
        Some(reached) if at < reached => "done",
        Some(reached) if at == reached => "now",
        _ => "todo",
    };
    let steps: Vec<Value> = steps.iter().enumerate().map(|(at, (_, label))| json!({ "label": label, "state": state(at) })).collect();
    json!({ "active": true, "operation": operation, "title": title, "rolling_back": flag["step"] == "rollback", "steps": steps })
}

pub fn never_cached(mut response: Response) -> Response {
    let value = axum::http::HeaderValue::from_static("max-age=0, no-cache, no-store, must-revalidate, private");
    response.headers_mut().insert(axum::http::header::CACHE_CONTROL, value);
    response
}

pub async fn status(State(app): State<App>) -> Response {
    never_cached(Json(progress(&app)).into_response())
}

pub async fn page(State(app): State<App>) -> Response {
    let status = progress(&app);
    if status["active"] == false {
        return never_cached(redirect("/"));
    }
    let text = |value: &Value| value.as_str().unwrap_or("").to_string();
    let steps = status["steps"].as_array().into_iter().flatten();
    let steps: Vec<_> = steps.map(|step| context! { label => text(&step["label"]), state => text(&step["state"]) }).collect();
    let status = context! {
        title => text(&status["title"]), operation => text(&status["operation"]), rolling_back => status["rolling_back"] == true, steps,
    };
    // 這個頁面不能讀資料庫，資料庫可能正在重建。
    match pages::plain("maintenance.html", context! { status }) {
        Ok(html) => never_cached((StatusCode::SERVICE_UNAVAILABLE, Html(html)).into_response()),
        Err(error) => {
            eprintln!("維護頁：{error:#}");
            StatusCode::SERVICE_UNAVAILABLE.into_response()
        }
    }
}
