//! 帳號相關的網頁。範本在 templates/，由 scripts/convert-templates.py 從 Django 版轉換而來。

use std::sync::LazyLock;

use axum::{
    http::StatusCode,
    response::{Html, IntoResponse},
};
use chrono::{DateTime, Utc};
use include_dir::{Dir, include_dir};
use minijinja::{Environment, UndefinedBehavior, Value, context};

use crate::{
    site::Site,
    users::Role,
    visit::Visit,
    web::{Answer, Error},
};

static FILES: Dir = include_dir!("$CARGO_MANIFEST_DIR/templates");

/// Django 的 escape()。
pub fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#x27;")
}

static PAGES: LazyLock<Environment<'static>> = LazyLock::new(|| {
    let mut pages = Environment::new();
    // 沒有傳入的內容當成空的，和 Django 相同。
    pages.set_undefined_behavior(UndefinedBehavior::Chainable);
    pages.set_formatter(|out, _, value| {
        let text = value.to_string();
        // 只有程式自己組出的 HTML 可以原樣輸出，其他一律跳脫。
        out.write_str(&if value.is_safe() { text } else { escape(&text) }).map_err(minijinja::Error::from)
    });
    pages.add_filter("group4", |text: String| {
        let letters: Vec<char> = text.chars().collect();
        letters.chunks(4).map(|part| part.iter().collect::<String>()).collect::<Vec<_>>().join(" ")
    });
    // 時間在傳進範本之前就轉成當地時間，這裡只決定要顯示多少。
    pages.add_filter("date", |text: String, format: String| if format.contains('H') { text } else { text.chars().take(10).collect() });
    let mut folders = vec![&FILES];
    while let Some(folder) = folders.pop() {
        folders.extend(folder.dirs());
        for file in folder.files() {
            let source = file.contents_utf8().expect("範本是 UTF-8");
            pages.add_template(file.path().to_str().expect("範本名稱是 UTF-8"), source).expect("範本的寫法正確");
        }
    }
    pages
});

/// 不需要資料庫的頁面。
pub fn plain(name: &str, values: Value) -> Result<String, minijinja::Error> {
    PAGES.get_template(name)?.render(values)
}

pub fn html(text: String) -> Value {
    Value::from_safe_string(text)
}

pub fn local_time(visit: &Visit, at: DateTime<Utc>) -> String {
    at.with_timezone(&visit.app.config.time_zone).format("%Y/%m/%d %H:%M").to_string()
}

pub async fn show(visit: &Visit, status: StatusCode, name: &str, extra: Value) -> Answer {
    let site = Site::current(&visit.app.pool).await?;
    let user = visit.user();
    let account = context! {
        is_authenticated => user.is_some(),
        role => user.as_ref().map_or("", |user| user.role.name()),
        email => user.as_ref().map_or("", |user| user.email.as_str()),
        is_admin => user.as_ref().is_some_and(|user| user.role == Role::Admin),
    };
    let next = param(visit, "next");
    let base = context! {
        site_name => site.name.as_str(),
        site_notice => site.active_notice(Utc::now()).map(|notice| {
            let text = |name: &str| notice[name].as_str().unwrap_or("").to_string();
            context! { id => text("id"), text => text("text"), link => text("link"), level => text("level") }
        }),
        user => account.clone(),
        request => context! { user => account, path => visit.path.clone() },
        messages => visit.messages().into_iter().map(|message| message.text).collect::<Vec<_>>(),
        csrf_input => html(format!("<input type=\"hidden\" name=\"csrfmiddlewaretoken\" value=\"{}\">", visit.spare_csrf_token())),
        redirect_field => html(match &next {
            Some(next) => format!("<input type=\"hidden\" name=\"next\" value=\"{}\">", escape(next)),
            None => String::new(),
        }),
        purpose => purpose(next.as_deref().unwrap_or("")),
        providers => visit.app.config.google.is_some(),
    };
    let page = PAGES.get_template(name).and_then(|page| page.render(context! { ..extra, ..base }));
    match page {
        Ok(page) => {
            if page.contains("csrfmiddlewaretoken") {
                visit.csrf_token();
            }
            Ok((status, Html(page)).into_response())
        }
        Err(error) => {
            eprintln!("範本 {name}：{error:#}");
            Err(Error::Broken("無法產生網頁"))
        }
    }
}

pub async fn page(visit: &Visit, name: &str, extra: Value) -> Answer {
    show(visit, StatusCode::OK, name, extra).await
}

pub async fn missing(visit: &Visit) -> Answer {
    show(visit, StatusCode::NOT_FOUND, "404.html", context! {}).await
}

/// 表單或網址裡的參數；空字串等於沒有。
pub fn param(visit: &Visit, name: &str) -> Option<String> {
    let from_form = visit.form().get(name).filter(|value| !value.is_empty()).map(str::to_string);
    from_form.or_else(|| visit.query().get(name).filter(|value| !value.is_empty()).map(str::to_string))
}

/// 「請先確認是你本人」頁面說明的用途，由之後要回去的網址決定。
fn purpose(next: &str) -> &'static str {
    const PURPOSES: [(&str, &str); 7] = [
        ("/accounts/2fa/totp/deactivate/", "停用雙因素驗證"),
        ("/accounts/2fa/recovery-codes/regenerate/", "重新產生復原碼"),
        ("/accounts/2fa/totp/activate/", "啟用雙因素驗證"),
        ("/accounts/google/", "綁定或解除 Google 帳號"),
        ("/accounts/password/change/", "變更密碼"),
        ("/app/admin/members/", "管理成員"),
        ("/accounts/manage/", "管理成員"),
    ];
    PURPOSES.iter().find(|(prefix, _)| next.starts_with(prefix)).map_or("這項操作", |(_, label)| label)
}

// ---- 表單欄位 -------------------------------------------------------------------------------

/// 一個輸入欄位；產生的 HTML 和 Django 相同。
#[derive(Default)]
pub struct Field<'a> {
    pub name: &'a str,
    pub label: &'a str,
    /// 沒有指定時是密碼欄位，內容不會送回瀏覽器。
    pub email: Option<&'a str>,
    /// 中間的屬性，例如 placeholder。
    pub attributes: &'a str,
    pub help: &'a str,
    pub errors: &'a [String],
}

pub fn error_list(errors: &[String], attributes: &str) -> String {
    if errors.is_empty() {
        return String::new();
    }
    let items: String = errors.iter().map(|error| format!("<li>{}</li>", escape(error))).collect();
    format!("<ul class=\"errorlist{attributes}>{items}</ul>")
}

impl Field<'_> {
    fn errors_html(&self) -> String {
        error_list(self.errors, &format!("\" id=\"id_{}_error\"", self.name))
    }

    fn html(&self) -> String {
        let name = self.name;
        let mut out = match self.email {
            Some("") => format!("<input type=\"email\" name=\"{name}\""),
            Some(value) => format!("<input type=\"email\" name=\"{name}\" value=\"{}\"", escape(value)),
            None => format!("<input type=\"password\" name=\"{name}\""),
        };
        out += &format!(" {} required", self.attributes);
        let mut described = Vec::new();
        if !self.help.is_empty() {
            described.push(format!("id_{name}_helptext"));
        }
        if !self.errors.is_empty() {
            out += " aria-invalid=\"true\"";
            described.push(format!("id_{name}_error"));
        }
        if !described.is_empty() {
            out += &format!(" aria-describedby=\"{}\"", described.join(" "));
        }
        out + &format!(" id=\"id_{name}\">")
    }

    pub fn value(&self) -> Value {
        context! {
            html => html(self.html()),
            errors => self.errors.to_vec(),
            errors_html => html(self.errors_html()),
            help_text => html(self.help.to_string()),
            auto_id => format!("id_{}", self.name),
            id_for_label => format!("id_{}", self.name),
            label_tag => html(format!("<label for=\"id_{}\">{}：</label>", self.name, self.label)),
        }
    }

    /// Django 的 form.as_p 裡的一段。
    pub fn paragraph(&self) -> String {
        let errors = if self.errors.is_empty() { String::new() } else { self.errors_html() + "\n  " };
        let help = match self.help {
            "" => String::new(),
            help => format!("\n      <span class=\"helptext\" id=\"id_{}_helptext\">{help}</span>\n    ", self.name),
        };
        format!("{errors}<p>\n    <label for=\"id_{}\">{}：</label>\n    {}\n    {help}\n    \n  </p>", self.name, self.label, self.html())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_template_is_valid_and_escapes_text() {
        for name in ["users/recovery_codes.html", "mfa/index.html", "account/login.html", "404.html"] {
            PAGES.get_template(name).unwrap();
        }
        let page = PAGES.render_str("{{ a }}{{ b }}", context! { a => "<'\">&", b => html("<i>".into()) }).unwrap();
        assert_eq!(page, "&lt;&#x27;&quot;&gt;&amp;<i>");
    }

    #[test]
    fn fields_look_like_django() {
        let errors = ["此為必需欄位。".to_string()];
        let field = Field { name: "login", email: Some("x\""), attributes: "maxlength=\"320\"", errors: &errors, ..Field::default() };
        assert_eq!(
            field.html(),
            "<input type=\"email\" name=\"login\" value=\"x&quot;\" maxlength=\"320\" required aria-invalid=\"true\" aria-describedby=\"id_login_error\" id=\"id_login\">"
        );
        assert_eq!(field.errors_html(), "<ul class=\"errorlist\" id=\"id_login_error\"><li>此為必需欄位。</li></ul>");
    }
}
