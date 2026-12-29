//! 帳號資料、權限和稽核記錄。

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::{FromRow, PgConnection, PgPool};
use uuid::Uuid;

use crate::{
    django::{self, ResetSubject},
    notices,
    passwords::Person,
};

#[derive(Clone, Copy, PartialEq, Debug, sqlx::Type)]
#[sqlx(type_name = "varchar", rename_all = "lowercase")]
pub enum Role {
    Admin,
    Editor,
    Viewer,
}

impl Role {
    pub const ALL: [Role; 3] = [Role::Admin, Role::Editor, Role::Viewer];

    pub fn of(name: &str) -> Option<Role> {
        Role::ALL.into_iter().find(|role| role.name() == name)
    }

    pub fn name(self) -> &'static str {
        match self {
            Role::Admin => "admin",
            Role::Editor => "editor",
            Role::Viewer => "viewer",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Role::Admin => "Admin",
            Role::Editor => "Editor",
            Role::Viewer => "Viewer",
        }
    }
}

#[derive(Clone, FromRow)]
pub struct User {
    pub id: Uuid,
    pub username: String,
    pub first_name: String,
    pub last_name: String,
    pub email: String,
    pub display_name: String,
    pub role: Role,
    pub password: String,
    pub is_active: bool,
    pub pending_activation: bool,
    pub activation_nonce: Uuid,
    pub session_version: i64,
    pub last_login: Option<DateTime<Utc>>,
    pub date_joined: DateTime<Utc>,
}

/// 驗證器 App（mfa_authenticator，type = totp）。
#[derive(Clone, FromRow)]
pub struct Totp {
    pub id: i64,
    pub data: Value,
    pub created_at: DateTime<Utc>,
    pub last_used_at: Option<DateTime<Utc>>,
}

impl Totp {
    fn verifiers(&self) -> Vec<&str> {
        self.data["recovery_verifiers"].as_array().map(|list| list.iter().filter_map(Value::as_str).collect()).unwrap_or_default()
    }

    pub fn codes_left(&self) -> usize {
        self.verifiers().len()
    }

    /// 用掉一組復原碼；沒有相符的回傳 false。
    pub fn use_recovery_code(&mut self, candidates: &[String]) -> bool {
        let is_used = |value: &str| candidates.iter().any(|candidate| django::same(value, candidate));
        let left: Vec<String> = self.verifiers().into_iter().filter(|value| !is_used(value)).map(str::to_string).collect();
        let found = left.len() != self.codes_left();
        if found {
            self.data["recovery_verifiers"] = json!(left);
        }
        found
    }
}

impl User {
    pub async fn find(db: &PgPool, id: Uuid) -> sqlx::Result<Option<User>> {
        sqlx::query_as("SELECT * FROM users_user WHERE id = $1").bind(id).fetch_optional(db).await
    }

    pub async fn lock(db: &mut PgConnection, id: Uuid) -> sqlx::Result<Option<User>> {
        sqlx::query_as("SELECT * FROM users_user WHERE id = $1 FOR UPDATE").bind(id).fetch_optional(db).await
    }

    /// 這個電子郵件可以登入的帳號；已驗證的地址優先。
    pub async fn by_email(db: &PgPool, email: &str) -> sqlx::Result<Vec<User>> {
        if email.contains('\0') {
            return Ok(Vec::new());
        }
        let verified: Vec<User> = sqlx::query_as(
            "SELECT u.* FROM users_user u WHERE u.id IN (SELECT user_id FROM account_emailaddress WHERE email = $1 AND verified)",
        )
        .bind(email)
        .fetch_all(db)
        .await?;
        if !verified.is_empty() {
            return Ok(verified);
        }
        sqlx::query_as(
            "SELECT u.* FROM users_user u WHERE u.email = $1 OR u.id IN (SELECT user_id FROM account_emailaddress WHERE email = $1)",
        )
        .bind(email)
        .fetch_all(db)
        .await
    }

    pub fn session_hash(&self, secret: &str) -> String {
        django::session_hash(&self.password, self.session_version, secret)
    }

    pub fn person(&self) -> Person<'_> {
        Person { username: &self.username, first_name: &self.first_name, last_name: &self.last_name, email: &self.email }
    }

    pub fn reset_subject(&self) -> ResetSubject<'_> {
        ResetSubject {
            id: self.id,
            password: &self.password,
            last_login: self.last_login,
            email: &self.email,
            session_version: self.session_version,
        }
    }

    pub async fn totp(&self, db: &PgPool) -> sqlx::Result<Option<Totp>> {
        sqlx::query_as("SELECT * FROM mfa_authenticator WHERE user_id = $1 AND type = 'totp'").bind(self.id).fetch_optional(db).await
    }

    pub async fn lock_totp(&self, db: &mut PgConnection) -> sqlx::Result<Option<Totp>> {
        sqlx::query_as("SELECT * FROM mfa_authenticator WHERE user_id = $1 AND type = 'totp' FOR UPDATE")
            .bind(self.id)
            .fetch_optional(db)
            .await
    }

    /// 網站要求管理員開啟雙因素驗證，而這位管理員還沒有開。
    pub async fn must_set_up_mfa(&self, db: &PgPool) -> sqlx::Result<bool> {
        if self.role != Role::Admin {
            return Ok(false);
        }
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM documents_sitesettings WHERE id = 1 AND require_admin_mfa)
                AND NOT EXISTS (SELECT 1 FROM mfa_authenticator WHERE user_id = $1 AND type = 'totp')",
        )
        .bind(self.id)
        .fetch_one(db)
        .await
    }

    /// 現在就能使用管理功能的管理員。
    pub async fn acts_as_admin(&self, db: &PgPool) -> sqlx::Result<bool> {
        Ok(self.role == Role::Admin && !self.must_set_up_mfa(db).await?)
    }

    pub async fn set_password(&mut self, db: &mut PgConnection, hash: String) -> sqlx::Result<()> {
        sqlx::query("UPDATE users_user SET password = $2, updated_at = now() WHERE id = $1").bind(self.id).bind(&hash).execute(db).await?;
        self.password = hash;
        Ok(())
    }

    /// 登出所有裝置，也讓「10 天內不再詢問」失效。
    pub async fn revoke_sessions(&mut self, db: &mut PgConnection) -> sqlx::Result<()> {
        sqlx::query("UPDATE users_user SET session_version = session_version + 1, updated_at = now() WHERE id = $1")
            .bind(self.id)
            .execute(db)
            .await?;
        self.session_version += 1;
        Ok(())
    }

    pub async fn confirm_email(&self, db: &mut PgConnection) -> sqlx::Result<()> {
        let done = sqlx::query("UPDATE account_emailaddress SET verified = true, \"primary\" = true WHERE user_id = $1 AND email = $2")
            .bind(self.id)
            .bind(&self.email)
            .execute(&mut *db)
            .await?;
        if done.rows_affected() == 0 {
            sqlx::query("INSERT INTO account_emailaddress (user_id, email, verified, \"primary\") VALUES ($1, $2, true, true)")
                .bind(self.id)
                .bind(&self.email)
                .execute(db)
                .await?;
        }
        Ok(())
    }

    /// 新增帳號。
    pub async fn insert(&self, db: &mut PgConnection) -> sqlx::Result<()> {
        sqlx::query(
            "INSERT INTO users_user (id, username, first_name, last_name, email, display_name, role, password, is_active, is_staff,
                                     is_superuser, pending_activation, activation_nonce, session_version, date_joined, updated_at)
             VALUES ($1, $2, '', '', $3, $4, $5, $6, $7, false, false, $8, $9, 0, $10, now())",
        )
        .bind(self.id)
        .bind(&self.username)
        .bind(&self.email)
        .bind(&self.display_name)
        .bind(self.role.name())
        .bind(&self.password)
        .bind(self.is_active)
        .bind(self.pending_activation)
        .bind(self.activation_nonce)
        .bind(self.date_joined)
        .execute(db)
        .await?;
        Ok(())
    }

    /// 還沒存進資料庫的帳號。
    pub fn new(username: String, email: String, display_name: String, role: Role, password: String) -> User {
        User {
            id: Uuid::new_v4(),
            username,
            first_name: String::new(),
            last_name: String::new(),
            email,
            display_name,
            role,
            password,
            is_active: true,
            pending_activation: false,
            activation_nonce: Uuid::new_v4(),
            session_version: 0,
            last_login: None,
            date_joined: Utc::now(),
        }
    }

    /// 帳號名稱或電子郵件是否已經有人使用。
    pub async fn taken(db: &PgPool, username: &str, email: &str) -> sqlx::Result<(bool, bool)> {
        sqlx::query_as(
            "SELECT EXISTS (SELECT 1 FROM users_user WHERE username = $1), EXISTS (SELECT 1 FROM users_user WHERE lower(email) = lower($2))",
        )
        .bind(username)
        .bind(email)
        .fetch_one(db)
        .await
    }

    /// 顯示的名字；沒有設定時是使用者名稱。
    pub fn name(&self) -> &str {
        if self.display_name.is_empty() { &self.username } else { &self.display_name }
    }

    pub fn payload(&self) -> Value {
        json!({ "id": self.id, "username": self.username, "email": self.email, "display_name": self.display_name, "role": self.role.name() })
    }
}

/// Django 的使用者名稱：文字、數字和 @ . + - _
pub fn is_username(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || "@.+-_".contains(c))
}

pub async fn audit(db: &mut PgConnection, action: &str, target: Uuid, actor: Option<Uuid>, metadata: Value) -> sqlx::Result<()> {
    sqlx::query("INSERT INTO users_auditlog (action, target_id, actor_id, metadata, created_at) VALUES ($1, $2, $3, $4, now())")
        .bind(action)
        .bind(target)
        .bind(actor)
        .bind(&metadata)
        .execute(&mut *db)
        .await?;
    notices::audited(db, action, target, actor, &metadata).await
}

/// 帳號對自己做的事。
pub async fn audit_self(db: &mut PgConnection, action: &str, user: Uuid) -> sqlx::Result<()> {
    audit(db, action, user, Some(user), json!({})).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_recovery_code_works_once() {
        let data = json!({ "secret": "s", "recovery_verifiers": ["a", "b", "c"] });
        let mut totp = Totp { id: 1, data, created_at: Utc::now(), last_used_at: None };
        assert!(!totp.use_recovery_code(&["x".into()]));
        assert!(totp.use_recovery_code(&["x".into(), "b".into()]));
        assert!(!totp.use_recovery_code(&["b".into()]));
        assert_eq!((totp.codes_left(), &totp.data["secret"]), (2, &json!("s")));
    }

    #[test]
    fn usernames() {
        assert!(is_username("a.b-c_d+e@f") && is_username("王小明"));
        assert!(!is_username("a b") && !is_username("") && !is_username("a/b"));
    }
}
