//! Knowledge Hub 後端的 Rust 版。API 與 Django 版相同；人臉辨識的計算由 km 的 ai 服務做。

mod accounts;
mod activity;
mod addresses;
mod admin;
mod ai;
mod backup_command;
mod backup_schedule;
mod backup_store;
mod backup_worker;
mod backups;
mod chat;
mod clipper;
mod collections;
mod commands;
mod comment_review;
mod comment_rules;
mod comments;
mod config;
mod connections;
mod covers;
mod css;
mod django;
mod documents;
mod face_admin;
mod face_index;
mod face_service;
mod faces;
mod files;
mod gallery_block;
mod google;
mod images;
mod input;
mod limits;
mod link_check;
mod linkbook_api;
mod linkbooks;
mod links;
mod mail;
mod maintenance;
mod markup;
mod mcp;
mod members;
mod messaging;
mod messenger;
mod mfa;
mod mistakes;
mod notices;
mod oauth;
mod pages;
mod passwords;
mod pdf;
mod people;
mod photo_dates;
mod pictures;
mod preview;
mod publication;
mod publishing;
mod quota;
mod ranges;
mod reading;
mod reading_copy;
mod registering;
mod restore;
mod schema;
mod setup;
mod setup_restore;
mod shared_state;
mod site;
mod system;
mod taxonomy;
mod telegram;
mod text;
mod trash;
mod users;
mod versions;
mod videos;
mod visit;
mod web;

use std::{net::SocketAddr, sync::Arc, time::Duration};

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State},
    http::StatusCode,
    middleware,
    response::{IntoResponse, Response},
    routing::{any, delete, get, patch, post, put},
};
use serde_json::json;
use sqlx::{PgPool, postgres::PgPoolOptions};
use tokio::sync::Semaphore;

use config::Config;
use limits::{Limiter, Limits};
use visit::{Gate, Need};

#[derive(Clone)]
pub struct App {
    pub pool: PgPool,
    pub config: Arc<Config>,
    /// 每個位址每小時最多回報 120 次瀏覽。
    pub views: Arc<Limiter>,
    pub limits: Arc<Limits>,
    pub settled: Arc<setup::Settled>,
    /// 同時處理幾張圖片。一張大圖解碼後可能要好幾百 MB。
    pub pictures: Arc<Semaphore>,
}

/// 所有網址，不含找不到時的處理。
pub fn routes(app: App) -> Router {
    let public = Router::new()
        .route("/api/public/articles/", get(publication::articles))
        .route("/api/public/articles/{id}/", get(publication::article))
        .route("/api/public/articles/{id}/view/", post(publication::record_view))
        .route("/api/public/articles/{id}/run/", post(preview::run_public))
        .route("/api/public/collections/", get(publication::collections))
        .route("/api/public/nav/", get(publication::nav))
        .route("/api/public/featured/", get(publication::featured))
        .route("/api/public/popular/", get(publication::popular))
        .method_not_allowed_fallback(web::method_not_allowed);
    let pages = Router::new()
        .route("/articles/", get(publication::site_page))
        .route("/articles/{id}/", get(publication::article_page))
        .method_not_allowed_fallback(web::method_not_allowed);
    let accounts = Router::new()
        .route("/", get(accounts::home))
        .route("/accounts/", get(accounts::index))
        .route("/accounts/login/", get(accounts::login).post(accounts::login))
        .route("/accounts/logout/", get(accounts::logout).post(accounts::logout))
        .route("/accounts/inactive/", get(accounts::inactive))
        .route("/accounts/signup/", get(accounts::signup).post(accounts::signup))
        .route("/accounts/reauthenticate/", get(accounts::reauthenticate).post(accounts::reauthenticate))
        .route("/accounts/password/change/", get(accounts::password_change).post(accounts::password_change))
        .route("/accounts/password/reset/", get(accounts::password_reset).post(accounts::password_reset))
        .route("/accounts/password/reset/done/", get(accounts::password_reset_done))
        .route("/accounts/password/reset/key/done/", get(accounts::password_reset_key_done))
        .route("/accounts/password/reset/key/{link}/", get(accounts::password_reset_key).post(accounts::password_reset_key))
        .route("/accounts/activate/{id}/", get(accounts::activation_form).post(accounts::activation_form))
        .route("/accounts/activate/{id}/{token}/", get(accounts::activation_link))
        .route("/accounts/manage/", get(members::manage).post(members::manage))
        .route("/accounts/manage/{id}/", get(members::manage_one).post(members::manage_one))
        .route("/accounts/2fa/", get(mfa::index))
        .route("/accounts/2fa/authenticate/", get(mfa::authenticate).post(mfa::authenticate))
        .route("/accounts/2fa/trust/", get(mfa::trust).post(mfa::trust))
        .route("/accounts/2fa/reauthenticate/", get(accounts::mfa_reauthenticate).post(accounts::mfa_reauthenticate))
        .route("/accounts/2fa/totp/activate/", get(mfa::activate).post(mfa::activate))
        .route("/accounts/2fa/totp/deactivate/", get(mfa::deactivate).post(mfa::deactivate))
        .route("/accounts/2fa/recovery-codes/regenerate/", get(mfa::regenerate).post(mfa::regenerate))
        .route("/accounts/3rdparty/", get(google::connections).post(google::connections))
        .route("/accounts/3rdparty/login/cancelled/", get(accounts::social_cancelled))
        .route("/accounts/3rdparty/login/error/", get(accounts::social_error))
        .route("/accounts/google/connect/", any(google::connect))
        .route("/accounts/google/login/", any(google::login))
        .route("/accounts/google/login/callback/", any(google::callback))
        .route("/accounts/google/login/token/", any(accounts::unavailable))
        .route("/accounts/email/", any(accounts::unavailable))
        .route("/accounts/password/set/", any(accounts::unavailable))
        .method_not_allowed_fallback(web::method_not_allowed)
        .route("/identity/o/authorize", any(oauth::authorize))
        .route("/identity/clip/authorize", any(oauth::authorize_clip))
        .layer(middleware::from_fn_with_state(app.clone(), visit::page));
    let accounts = accounts.route("/api/connect/mcp", any(mcp::endpoint));
    let connect = Router::new()
        .route("/identity/o/api/token", any(oauth::token))
        .route("/identity/o/api/revoke", any(oauth::revoke))
        .route("/.well-known/oauth-protected-resource/api/connect/mcp", any(oauth::protected_resource))
        .route("/.well-known/oauth-authorization-server", any(oauth::server_metadata));
    // 擴充功能用自己的權杖，不看瀏覽器的登入，所以也沒有 CSRF 要檢查。
    let extension = Router::new()
        .route("/api/clipper/options/", get(clipper::options))
        .route("/api/clipper/check/", post(clipper::check))
        .route("/api/clipper/drafts/", post(clipper::new_draft))
        .route("/api/clipper/drafts/{id}/", delete(clipper::cancel))
        .route("/api/clipper/drafts/{id}/images/", post(clipper::add_image))
        .route("/api/clipper/drafts/{id}/finish/", post(clipper::finish))
        .method_not_allowed_fallback(web::method_not_allowed)
        .layer(middleware::from_fn_with_state(app.clone(), clipper::gate))
        .layer(DefaultBodyLimit::disable());
    let api = |need, csrf_cookie, router: Router<App>| {
        let gate = Gate { app: app.clone(), need, csrf_cookie };
        router.method_not_allowed_fallback(web::method_not_allowed).layer(middleware::from_fn_with_state(gate, visit::api))
    };
    let open = Router::new()
        .route("/api/site/", get(site::settings).patch(site::settings))
        .route("/api/setup/verify", post(setup::verify))
        .route("/api/setup/restore/verify", post(setup_restore::verify))
        .route("/api/setup/restore/backups", get(setup_restore::list))
        .route("/api/setup/restore", post(setup_restore::start))
        .route("/api/setup/takeover", get(setup_restore::takeover).post(setup_restore::takeover))
        .route("/api/setup/complete", post(setup::complete));
    let public_comments = Router::new()
        .route("/api/public/articles/{id}/comments/", get(comments::comments).post(comments::comments))
        .route("/api/public/articles/{id}/comments/token/", post(comments::token))
        .route("/api/public/comments/{id}/", delete(comments::own_comment));
    let comment_admin = Router::new()
        .route("/api/admin/comments/", get(comment_review::list))
        .route("/api/admin/comments/summary/", get(comment_review::summary))
        .route("/api/admin/comments/actions/", post(comment_review::actions))
        .route("/api/admin/comments/undo/", post(comment_review::undo))
        .route("/api/admin/comments/settings/", get(comment_review::settings).put(comment_review::update_settings))
        .route("/api/admin/comments/{id}/reply/", post(comment_review::reply))
        .route("/api/documents/{id}/comments-enabled/", put(comment_review::document_switch));
    let people = Router::new()
        .route("/api/admin/faces/", get(face_admin::show).put(face_admin::update).delete(face_admin::delete))
        .route("/api/admin/faces/download/", post(face_admin::download))
        .route("/api/admin/faces/reprocess/", post(face_admin::reprocess))
        .route("/api/faces/status/", get(people::status))
        .route("/api/faces/people/", get(people::list))
        .route("/api/faces/people/{id}/", get(people::show).patch(people::update).delete(people::delete))
        .route("/api/faces/people/{id}/merge/", post(people::merge))
        .route("/api/faces/people/{id}/photos/", get(people::photos))
        .route("/api/faces/people/{id}/faces/", get(people::faces_of))
        .route("/api/faces/people/{id}/similar/", post(people::similar))
        .route("/api/faces/jobs/{id}/", get(people::job))
        .route("/api/faces/unnamed/", get(people::unnamed))
        .route("/api/faces/together/", get(people::together))
        .route("/api/faces/faces/", post(people::act));
    let admin = Router::new().route("/api/users/", get(members::list)).route("/api/users/{id}/", get(members::detail));
    let accounts = accounts
        .merge(api(Need::Anyone, false, open.merge(public_comments)))
        .merge(api(Need::Admin, false, comment_admin.merge(people)))
        .merge(api(Need::Anyone, true, Router::new().route("/api/setup/", get(setup::status))))
        .merge(api(Need::Member, true, Router::new().route("/api/auth/me", get(members::me).patch(members::update_me))))
        .merge(api(Need::Admin, true, admin))
        .merge(api(Need::Admin, false, Router::new().route("/api/admin/security/", get(members::security).put(members::update_security))));
    let library = Router::new()
        .route("/api/documents/", get(documents::index).post(documents::index))
        .route("/api/documents/new/", post(documents::new_markdown))
        .route("/api/documents/bulk/", post(documents::bulk))
        .route("/api/documents/{id}/", get(documents::show).patch(documents::update).delete(documents::delete))
        .route("/api/documents/{id}/favorite/", put(documents::favorite).delete(documents::favorite))
        .route("/api/documents/{id}/view/", post(documents::record_view))
        .route("/api/documents/{id}/activity/", get(documents::document_activity))
        .route("/api/documents/{id}/pages/", get(documents::matching_pages))
        .route("/api/documents/{id}/download/", get(versions::download_current))
        .route("/api/documents/{id}/markdown/", get(versions::edit_page).post(versions::edit))
        .route("/api/documents/{id}/versions/", get(versions::history).post(versions::upload))
        .route("/api/documents/{id}/versions/{version}/", get(versions::show))
        .route("/api/documents/{id}/versions/{version}/download/", get(versions::download))
        .route("/api/documents/{id}/versions/{version}/reading/", get(versions::reading))
        .route("/api/documents/{id}/versions/{version}/restore/", post(versions::restore))
        .route("/api/documents/{id}/preview/", post(preview::issue))
        .route("/api/documents/{id}/versions/{version}/preview/", post(preview::issue_version))
        .route("/api/read/articles/{id}/run/", post(preview::run_reader))
        .route("/api/activity/", get(documents::activity_feed))
        .route("/api/me/recent/", get(documents::recent))
        .route("/api/trash/", get(trash::list))
        .route("/api/trash/{id}/restore/", post(trash::restore))
        .route("/api/mistakes/", get(mistakes::overview))
        .route("/api/mistakes/find/", get(mistakes::find))
        .route("/api/mistakes/books/", post(mistakes::create))
        .route("/api/mistakes/books/{id}/", get(mistakes::show))
        .route("/api/mistakes/books/{id}/items/", post(mistakes::add))
        .route("/api/mistakes/books/{id}/order/", put(mistakes::reorder))
        .route("/api/mistakes/items/{id}/", get(mistakes::item).patch(mistakes::item).delete(mistakes::item))
        .route("/api/mistakes/items/{id}/learned/", put(mistakes::learned))
        .route("/api/mistakes/items/{id}/photo/", post(mistakes::photo))
        .route("/api/mistakes/items/{id}/restore/", post(mistakes::restore))
        .route("/api/read/nav/", get(reading::nav))
        .route("/api/read/articles/", get(reading::articles))
        .route("/api/read/articles/{id}/", get(reading::article));
    let taxonomy = Router::new()
        .route("/api/categories/", get(taxonomy::category_list).post(taxonomy::create_category))
        .route("/api/categories/{id}/", get(taxonomy::category).patch(taxonomy::update_category).delete(taxonomy::delete_category))
        .route("/api/categories/{id}/move/", post(taxonomy::move_category))
        .route("/api/tags/", get(taxonomy::tag_list).post(taxonomy::create_tag))
        .route("/api/tags/{id}/", get(taxonomy::tag).patch(taxonomy::update_tag).delete(taxonomy::delete_tag));
    let merging = Router::new().route("/api/tags/merge/", post(taxonomy::merge_tags));
    let managed = Router::new()
        .route("/api/documents/{id}/html-mode/", put(documents::html_mode))
        .route("/api/documents/{id}/versions/{version}/delete/", post(versions::delete))
        .route("/api/documents/{id}/publication/", get(publishing::manage).post(publishing::manage).delete(publishing::manage))
        .route("/api/documents/{id}/public-views/", get(publishing::document_views))
        .route("/api/trash/{id}/delete/", post(trash::delete))
        .route("/api/admin/mistakes/", get(mistakes::settings).put(mistakes::settings))
        .route("/api/admin/clipper/", get(clipper::settings).put(clipper::settings))
        .route("/api/admin/linkbooks/", get(linkbook_api::settings).put(linkbook_api::settings))
        .route("/api/site/notice/", put(site::notice))
        .route("/api/site/gallery/", put(site::gallery))
        .route("/api/site/cover/", put(site::cover))
        .route("/api/site/wording/", put(site::wording))
        .route("/api/admin/about/", get(admin::about))
        .route("/api/admin/getting-started/", get(admin::getting_started))
        .route("/api/admin/audit/", get(admin::audit_feed))
        .route("/api/admin/system/", get(system::status))
        .route("/api/admin/system/maintenance/", post(system::maintenance))
        .route("/api/admin/messaging/", get(messaging::show))
        .route("/api/admin/messaging/token/", put(messaging::token).delete(messaging::token))
        .route("/api/admin/messaging/link/", post(messaging::link).delete(messaging::link))
        .route("/api/admin/messaging/link/{number}/", get(messaging::link_status))
        .route("/api/admin/messaging/events/", put(messaging::events))
        .route("/api/admin/messaging/test/", post(messaging::send_test))
        .route("/api/admin/messaging/uploads/", put(messaging::update_uploads))
        .route("/api/admin/backups/", get(backups::index).post(backups::index))
        .route("/api/admin/backups/schedule/", put(backups::schedule))
        .route("/api/admin/backups/failures/{number}/", delete(backups::dismiss))
        .route("/api/admin/backups/{name}/", delete(backups::delete))
        .route("/api/admin/backups/{name}/restore", post(backups::restore))
        .route("/api/admin/site/", get(backups::site))
        .route("/api/admin/site/reset", post(backups::reset))
        .route("/api/admin/storage/", get(quota::storage).put(quota::storage))
        .route("/api/admin/public-overview/", get(publishing::overview))
        .route("/api/admin/featured/", get(publishing::featured).put(publishing::featured));
    let linkbooks = Router::new()
        .route("/api/linkbooks/", get(linkbook_api::overview).post(linkbook_api::overview))
        .route("/api/linkbooks/search/", get(linkbook_api::search))
        .route("/api/linkbooks/shelf/", get(linkbook_api::shelf))
        .route("/api/linkbooks/{id}/", get(linkbook_api::book))
        .route("/api/linkbooks/{id}/items/", post(linkbook_api::new_item))
        .route("/api/linkbooks/{id}/check/", post(linkbook_api::check))
        .route("/api/linkbooks/{id}/import/", post(linkbook_api::import))
        .route("/api/linkbooks/{id}/groups/", put(linkbook_api::groups))
        .route("/api/linkbooks/connections/", get(connections::list))
        .route("/api/linkbooks/connections/{id}/", patch(connections::update).delete(connections::remove))
        .route("/api/linkbooks/connections/{id}/stop/", post(connections::stop))
        .route("/api/clipper/connections/", get(clipper::connection_list))
        .route("/api/clipper/connections/{id}/", delete(clipper::remove_connection))
        .route("/api/clipper/connections/{id}/stop/", post(clipper::stop_connection))
        .route("/api/linkbooks/items/change/", post(linkbook_api::change_many))
        .route("/api/linkbooks/items/remove/", post(linkbook_api::remove_many))
        .route("/api/linkbooks/items/restore/", post(linkbook_api::restore_many))
        .route("/api/linkbooks/items/{id}/", get(linkbook_api::item).patch(linkbook_api::item).delete(linkbook_api::item))
        .route("/api/linkbooks/items/{id}/restore/", post(linkbook_api::restore));
    let library = api(Need::Member, false, library)
        .merge(api(Need::HiddenAdmin, false, linkbooks))
        .merge(api(Need::Admin, false, managed))
        // 上傳的大小由每種檔案自己的上限決定。
        .layer(DefaultBodyLimit::disable());
    // Django 版沒有規定這些回應要不要暫存。
    let links = Router::new()
        .route("/api/admin/broken-links/", get(link_check::broken_links))
        .route("/api/documents/resolve/", get(links::states))
        .route("/api/documents/incoming-links/", get(links::incoming))
        .route("/api/documents/{id}/links/", get(links::of_document))
        .route("/api/documents/{id}/images/", post(images::upload))
        .route("/api/documents/{id}/image-sizes/", get(images::sizes))
        .route("/api/documents/{id}/album-cover/", get(images::album_cover))
        .route("/api/documents/{id}/videos/", post(videos::upload));
    // 訪客看得到公開文章裡的圖片和影片；瀏覽器可以短暫保留。
    let media = Router::new()
        .route("/api/images/{id}/", get(images::show))
        .route("/api/images/{id}/thumb/", get(images::thumbnail))
        .route("/api/images/{id}/cover/", get(images::cover))
        .route("/api/videos/{id}/", get(videos::show));
    let links = api(Need::Member, false, links)
        .merge(api(Need::Editor, false, taxonomy))
        .merge(api(Need::Admin, false, merging.route("/api/faces/faces/{id}/crop/", get(people::crop))))
        .merge(api(Need::Anyone, false, media))
        .layer(DefaultBodyLimit::disable());
    let health = Router::new().route("/api/health", get(health)).method_not_allowed_fallback(web::method_not_allowed);
    Router::new()
        .merge(public)
        .merge(pages)
        .merge(accounts)
        .merge(library)
        .merge(extension)
        .layer(middleware::from_fn(web::never_cache))
        .merge(links)
        .merge(connect)
        .route("/preview/{token}/", any(preview::show))
        .route("/api/maintenance", any(maintenance::status))
        .route("/maintenance/", any(maintenance::page))
        .merge(health)
        .with_state(app)
}

fn router(app: App) -> Router {
    let inner = routes(app.clone()).fallback_service(Router::new().fallback(web::not_found).with_state(app.clone()));
    // 包在外面一層，guard 才會在選擇網址和方法之前執行。
    Router::new().fallback_service(inner).layer(middleware::from_fn_with_state(app, web::guard))
}

async fn health(State(app): State<App>) -> Response {
    match sqlx::query("SELECT 1").execute(&app.pool).await {
        Ok(_) => Json(json!({ "status": "ok" })).into_response(),
        Err(_) => (StatusCode::SERVICE_UNAVAILABLE, Json(json!({ "status": "unavailable" }))).into_response(),
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    // manage.py 的指令名稱用底線，兩種寫法都可以。
    let command = arguments.first().map(|name| name.replace('_', "-"));
    let config = Config::from_env()?;
    if command.as_deref() == Some("health") {
        std::process::exit(tokio::task::spawn_blocking(move || commands::health(&config.listen)).await?);
    }
    // 資料庫暫時連不上也能啟動，/api/health 會回 503。
    let pool = PgPoolOptions::new().max_connections(10).acquire_timeout(Duration::from_secs(5)).connect_lazy(&config.database_url)?;
    if command.as_deref() == Some("clear-comments") {
        println!("清掉 {} 則留言", comments::purge(&pool).await?);
        return Ok(());
    }
    let _ = notices::ORIGIN.set(config.public_origin.clone());
    let app = App {
        limits: Arc::new(Limits::new()),
        settled: Arc::default(),
        pictures: Arc::new(Semaphore::new(std::thread::available_parallelism().map_or(2, |count| count.get().min(4)))),
        pool,
        config: Arc::new(config),
        views: Arc::new(Limiter::new(120, Duration::from_secs(3600))),
    };
    match command.as_deref() {
        None => {}
        Some("messenger") => {
            return tokio::select! {
                result = messenger::run(app) => result.map_err(|error| format!("{error:?}").into()),
                () = stop() => Ok(()),
            };
        }
        Some("faces") => {
            return tokio::select! {
                result = face_service::run(app) => result.map_err(|error| format!("{error:?}").into()),
                () = stop() => Ok(()),
            };
        }
        Some("backup-worker") => {
            return tokio::select! {
                result = backup_worker::run(app) => result,
                () = stop() => Ok(()),
            };
        }
        Some("backup") => std::process::exit(backup_command::run(&app, &arguments[1..]).await),
        Some(name) => std::process::exit(commands::run(&app, name, &arguments[1..]).await),
    }
    // 先更新資料庫再開放連線。連不上資料庫，或正在還原時，先啟動再繼續試。
    match commands::start(&app).await {
        Ok(()) => {}
        Err(backup_store::Failure::Told(problem)) => return Err(problem.into()),
        Err(backup_store::Failure::Broken(problem)) => {
            eprintln!("還沒有完成啟動的準備，稍後再試：{problem}");
            let app = app.clone();
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    match commands::start(&app).await {
                        Ok(()) => return println!("已完成啟動的準備"),
                        Err(problem) => eprintln!("還沒有完成啟動的準備，稍後再試：{}", problem.text()),
                    }
                }
            });
        }
    }
    let listener = tokio::net::TcpListener::bind(&app.config.listen).await?;
    println!("已啟動：http://{}", app.config.listen);
    axum::serve(listener, router(app).into_make_service_with_connect_info::<SocketAddr>()).with_graceful_shutdown(stop()).await?;
    Ok(())
}

/// Ctrl+C 或 docker stop：先處理完手上的請求再結束。
async fn stop() {
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("可以接收 SIGTERM");
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = terminate.recv() => {}
    }
}
