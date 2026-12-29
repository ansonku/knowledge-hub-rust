//! 寄信。有設定 SMTP 就寄出，沒有就存成檔案，和 Django 版相同。

use std::{
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    time::Duration,
};

use chrono::Utc;
use lettre::{
    AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor, message::header::ContentType, transport::smtp::authentication::Credentials,
};

use crate::{django, visit::Visit};

type Failure = Box<dyn std::error::Error + Send + Sync>;

async fn deliver(visit: &Visit, to: &str, subject: &str, body: &str) -> Result<(), Failure> {
    let config = &visit.app.config;
    let message = Message::builder()
        .from(config.mail_from.parse()?)
        .to(to.parse()?)
        .subject(subject)
        .header(ContentType::TEXT_PLAIN)
        .body(format!("{body}\n"))?;
    let Some(smtp) = &config.smtp else {
        // 信裡有密碼重設連結，只有執行程式的帳號可以讀。
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&config.mail_dir)?;
        let name = format!("{}-{}.log", Utc::now().format("%Y%m%d-%H%M%S"), django::random_key(12));
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(config.mail_dir.join(name))?;
        file.write_all(&message.formatted())?;
        return Ok(());
    };
    let mut transport = if smtp.tls {
        AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(&smtp.host)?
    } else {
        AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(&smtp.host)
    };
    transport = transport.port(smtp.port).timeout(Some(Duration::from_secs(10)));
    if !smtp.username.is_empty() {
        transport = transport.credentials(Credentials::new(smtp.username.clone(), smtp.password.clone()));
    }
    transport.build().send(message).await?;
    Ok(())
}

/// 寄出一封信；失敗只寫進記錄，不影響使用者正在做的事。
pub async fn send(visit: &Visit, to: &str, subject: &str, body: &str) -> bool {
    match deliver(visit, to, subject, body).await {
        Ok(()) => true,
        Err(error) => {
            eprintln!("信件寄送失敗：{error}");
            false
        }
    }
}

fn host(visit: &Visit) -> &str {
    visit.headers.get("host").and_then(|value| value.to_str().ok()).unwrap_or("Knowledge Hub")
}

/// 帳號頁寄出的信，前後有固定的問候。
pub async fn send_account(visit: &Visit, to: &str, subject: &str, body: &str) {
    let host = host(visit);
    let body = format!("來自{host}!的問候！\n\n{body}\n\n感謝您使用{host}。\n{host}");
    send(visit, to, &format!("[{host}] {subject}"), &body).await;
}

/// 通知帳號有變更，並附上變更的來源。
pub async fn send_change(visit: &Visit, to: &str, subject: &str, change: &str) {
    let agent = visit.headers.get("user-agent").and_then(|value| value.to_str().ok()).unwrap_or("");
    let agent: String = agent.chars().take(200).collect();
    let at = Utc::now().with_timezone(&visit.app.config.time_zone).format("%Y年%-m月%-d日 %H:%M");
    let body = format!(
        "您收到此封郵件是因為您的帳號已做出以下變更：\n\n{change}\n\n如果您沒有進行此變更，請立即採取適當的安全措施。\n此變更來源：\n- IP 位址：{}\n- 瀏覽器：{agent}\n- 日期：{at}",
        visit.address
    );
    send_account(visit, to, subject, &body).await;
}
