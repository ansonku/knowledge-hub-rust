//! 和 Django 相容的格式：簽章、session、密碼、一次性連結、加密的驗證器密鑰。
//! 兩邊用同一把 DJANGO_SECRET_KEY 時，可以互相讀取對方產生的內容。

use std::io::{Read, Write};

use aes::cipher::{BlockModeDecrypt, BlockModeEncrypt, KeyIvInit, block_padding::Pkcs7};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE, URL_SAFE_NO_PAD},
};
use chrono::{DateTime, Utc};
use hmac::{Hmac, KeyInit, Mac};
use serde_json::Value;
use sha1::Sha1;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

const LETTERS: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
const PASSWORD_ROUNDS: u32 = 1_000_000;
/// 解壓縮後最多這麼大；內容都有簽章，這只是最後一道保險。
const MOST_BYTES: u64 = 8 * 1024 * 1024;

pub fn now() -> i64 {
    Utc::now().timestamp()
}

pub fn same(a: &str, b: &str) -> bool {
    a.as_bytes().ct_eq(b.as_bytes()).into()
}

pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).expect("作業系統可以提供亂數");
    bytes
}

/// 從 `alphabet` 平均地挑出 `length` 個字。
pub fn random_text(length: usize, alphabet: &[u8]) -> String {
    let limit = 256 - 256 % alphabet.len();
    let mut out = String::with_capacity(length);
    while out.len() < length {
        for byte in random_bytes::<32>() {
            if usize::from(byte) < limit && out.len() < length {
                out.push(char::from(alphabet[usize::from(byte) % alphabet.len()]));
            }
        }
    }
    out
}

pub fn random_key(length: usize) -> String {
    random_text(length, LETTERS)
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn mac(key: &[u8], message: &[u8]) -> [u8; 32] {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC 接受任何長度");
    mac.update(message);
    mac.finalize().into_bytes().into()
}

pub fn salted_hmac(salt: &str, value: &str, secret: &str) -> [u8; 32] {
    mac(&Sha256::digest([salt.as_bytes(), secret.as_bytes()].concat()), value.as_bytes())
}

/// Python 的 json.dumps(separators=(",", ":"))：非 ASCII 寫成 \uXXXX。
fn ascii_json(value: &Value) -> String {
    let mut out = String::new();
    let mut units = [0; 2];
    for c in value.to_string().chars() {
        if c.is_ascii() {
            out.push(c);
        } else {
            c.encode_utf16(&mut units).iter().for_each(|unit| out.push_str(&format!("\\u{unit:04x}")));
        }
    }
    out
}

const BASE62: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

fn base62(mut number: i64) -> String {
    let mut out = Vec::new();
    while number > 0 {
        out.push(BASE62[(number % 62) as usize]);
        number /= 62;
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

fn from_base62(text: &str) -> Option<i64> {
    text.bytes().try_fold(0i64, |total, byte| {
        let digit = BASE62.iter().position(|&b| b == byte)?;
        total.checked_mul(62)?.checked_add(digit as i64)
    })
}

/// django.core.signing 的 Signer 與 TimestampSigner。
pub struct Signer {
    key: String,
    salt: &'static str,
    timed: bool,
}

impl Signer {
    pub fn sessions(secret: &str) -> Self {
        Signer { key: secret.into(), salt: "django.contrib.sessions.SessionStore", timed: true }
    }
    pub fn activation(secret: &str) -> Self {
        Signer { key: secret.into(), salt: "users.email-activation", timed: true }
    }
    pub fn messages(secret: &str) -> Self {
        Signer { key: format!("django.http.cookies{secret}"), salt: "django.contrib.messages", timed: true }
    }
    pub fn trust(secret: &str) -> Self {
        Signer { key: secret.into(), salt: "django.core.signing.Signer", timed: false }
    }

    /// 開始寫留言時發給訪客的代號。
    pub fn comments(secret: &str) -> Self {
        Signer { key: secret.into(), salt: "comments.token", timed: true }
    }

    fn signature(&self, value: &str) -> String {
        URL_SAFE_NO_PAD.encode(salted_hmac(&format!("{}signer", self.salt), value, &self.key))
    }

    fn sign_at(&self, value: &str, at: i64) -> String {
        let value = if self.timed { format!("{value}:{}", base62(at)) } else { value.to_string() };
        format!("{value}:{}", self.signature(&value))
    }

    fn unsign(&self, signed: &str, max_age: Option<i64>) -> Option<String> {
        let (value, signature) = signed.rsplit_once(':')?;
        if !same(signature, &self.signature(value)) {
            return None;
        }
        if !self.timed {
            return Some(value.to_string());
        }
        let (value, at) = value.rsplit_once(':')?;
        let at = from_base62(at)?;
        if max_age.is_some_and(|most| now() - at > most) {
            return None;
        }
        Some(value.to_string())
    }

    pub fn dump(&self, value: &Value, compress: bool) -> String {
        let data = ascii_json(value).into_bytes();
        if compress {
            let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
            if encoder.write_all(&data).is_ok()
                && let Ok(small) = encoder.finish()
                && small.len() + 1 < data.len()
            {
                return self.sign_at(&format!(".{}", URL_SAFE_NO_PAD.encode(small)), now());
            }
        }
        self.sign_at(&URL_SAFE_NO_PAD.encode(data), now())
    }

    pub fn load(&self, signed: &str, max_age: Option<i64>) -> Option<Value> {
        let value = self.unsign(signed, max_age)?;
        let data = match value.strip_prefix('.') {
            Some(small) => {
                let mut data = Vec::new();
                let small = URL_SAFE_NO_PAD.decode(small).ok()?;
                flate2::read::ZlibDecoder::new(small.as_slice()).take(MOST_BYTES).read_to_end(&mut data).ok()?;
                data
            }
            None => URL_SAFE_NO_PAD.decode(value).ok()?,
        };
        serde_json::from_slice(&data).ok()
    }
}

// ---- 密碼 ----------------------------------------------------------------------------------

fn pbkdf2(password: &str, salt: &str, rounds: u32) -> String {
    let mut out = [0; 32];
    pbkdf2::pbkdf2_hmac::<Sha256>(password.as_bytes(), salt.as_bytes(), rounds, &mut out);
    STANDARD.encode(out)
}

pub fn usable(password: &str) -> bool {
    !password.is_empty() && !password.starts_with('!')
}

pub fn unusable_password() -> String {
    format!("!{}", random_key(40))
}

/// 計算密碼要零點幾秒，放到專用的執行緒，才不會卡住其他請求。
pub async fn hash_password(password: &str) -> String {
    let password = password.to_string();
    tokio::task::spawn_blocking(move || {
        let salt = random_key(22);
        format!("pbkdf2_sha256${PASSWORD_ROUNDS}${salt}${}", pbkdf2(&password, &salt, PASSWORD_ROUNDS))
    })
    .await
    .expect("雜湊不會失敗")
}

pub async fn check_password(password: &str, stored: &str) -> bool {
    let (password, stored) = (password.to_string(), stored.to_string());
    tokio::task::spawn_blocking(move || {
        let parts: Vec<&str> = stored.split('$').collect();
        let ["pbkdf2_sha256", rounds, salt, hash] = parts[..] else {
            return false;
        };
        rounds.parse().is_ok_and(|rounds| rounds > 0 && same(&pbkdf2(&password, salt, rounds), hash))
    })
    .await
    .unwrap_or(false)
}

// ---- 由帳號資料算出的值 ----------------------------------------------------------------------

/// session 裡記下的指紋；改密碼或「登出所有裝置」後就不相符。
pub fn session_hash(password: &str, session_version: i64, secret: &str) -> String {
    hex(&if session_version == 0 {
        salted_hmac("django.contrib.auth.models.AbstractBaseUser.get_session_auth_hash", password, secret)
    } else {
        salted_hmac("users.User.session", &format!("{password}:{session_version}"), secret)
    })
}

pub struct ResetSubject<'a> {
    pub id: uuid::Uuid,
    pub password: &'a str,
    pub last_login: Option<DateTime<Utc>>,
    pub email: &'a str,
    pub session_version: i64,
}

const YEAR_2001: i64 = 978_307_200;
const RESET_SECONDS: i64 = 3600;

fn base36(mut number: i64) -> String {
    let mut out = Vec::new();
    while number > 0 {
        out.push(b"0123456789abcdefghijklmnopqrstuvwxyz"[(number % 36) as usize]);
        number /= 36;
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

fn reset_token_at(subject: &ResetSubject, at: i64, secret: &str) -> String {
    let login = subject.last_login.map(|at| at.format("%Y-%m-%d %H:%M:%S").to_string()).unwrap_or_default();
    // 只有使用中的帳號可以重設，所以最後固定是 True。
    let value = format!("{}{}{login}{at}{}:{}:True", subject.id, subject.password, subject.email, subject.session_version);
    let full = hex(&salted_hmac("django.contrib.auth.tokens.PasswordResetTokenGenerator", &value, secret));
    format!("{}-{}", base36(at), full.chars().step_by(2).collect::<String>())
}

/// Django 用伺服器的當地時間計算；容器裡是 UTC。
pub fn reset_token(subject: &ResetSubject, secret: &str) -> String {
    reset_token_at(subject, now() - YEAR_2001, secret)
}

pub fn reset_token_is_valid(subject: &ResetSubject, token: &str, secret: &str) -> bool {
    let Some((at, _)) = token.split_once('-') else { return false };
    let Ok(at) = i64::from_str_radix(at, 36) else { return false };
    same(&reset_token_at(subject, at, secret), token) && now() - YEAR_2001 - at <= RESET_SECONDS
}

// ---- 驗證器 ---------------------------------------------------------------------------------

/// 復原碼只存 HMAC。
pub fn recovery_verifier(code: &str, secret: &str) -> String {
    hex(&salted_hmac("users.mfa.recovery", code, secret))
}

/// Fernet：AES-128-CBC 加上 HMAC-SHA256。
pub struct Cipher {
    signing: [u8; 16],
    encryption: [u8; 16],
}

impl Cipher {
    /// 沒有設定 MFA_ENCRYPTION_KEY 時，由 DJANGO_SECRET_KEY 算出一把。
    pub fn new(key: Option<&str>, secret: &str) -> Option<Self> {
        let key: Vec<u8> = match key {
            Some(key) => URL_SAFE.decode(key).ok()?,
            None => salted_hmac("users.mfa.encryption", "", secret).to_vec(),
        };
        let (signing, encryption) = key.split_at_checked(16)?;
        Some(Cipher { signing: signing.try_into().ok()?, encryption: encryption.try_into().ok()? })
    }

    pub fn encrypt(&self, text: &str) -> String {
        let iv = random_bytes::<16>();
        let mut data = vec![0x80];
        data.extend(now().to_be_bytes());
        data.extend(iv);
        data.extend(cbc::Encryptor::<aes::Aes128>::new(&self.encryption.into(), &iv.into()).encrypt_padded_vec::<Pkcs7>(text.as_bytes()));
        let signature = mac(&self.signing, &data);
        data.extend(signature);
        URL_SAFE.encode(data)
    }

    pub fn decrypt(&self, token: &str) -> Option<String> {
        let data = URL_SAFE.decode(token).ok()?;
        let (body, signature) = data.split_at_checked(data.len().checked_sub(32)?)?;
        if body.len() < 25 || body[0] != 0x80 || !bool::from(mac(&self.signing, body).ct_eq(signature)) {
            return None;
        }
        let iv: [u8; 16] = body[9..25].try_into().ok()?;
        let text = cbc::Decryptor::<aes::Aes128>::new(&self.encryption.into(), &iv.into()).decrypt_padded_vec::<Pkcs7>(&body[25..]).ok()?;
        String::from_utf8(text).ok()
    }
}

const BASE32: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// 20 bytes 的驗證器密鑰，寫成 32 個 Base32 字元。
pub fn totp_secret() -> String {
    random_text(32, BASE32)
}

fn from_base32(text: &str) -> Option<Vec<u8>> {
    let (mut out, mut buffer, mut bits) = (Vec::new(), 0u32, 0);
    for byte in text.trim_end_matches('=').bytes() {
        let digit = BASE32.iter().position(|&b| b == byte.to_ascii_uppercase())? as u32;
        buffer = (buffer << 5) | digit;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    Some(out)
}

fn hotp(secret: &str, counter: u64) -> Option<String> {
    let mut mac = Hmac::<Sha1>::new_from_slice(&from_base32(secret)?).ok()?;
    mac.update(&counter.to_be_bytes());
    let digest = mac.finalize().into_bytes();
    let at = usize::from(digest[19] & 15);
    let value = u32::from_be_bytes(digest[at..at + 4].try_into().ok()?) & 0x7fff_ffff;
    Some(format!("{:06}", value % 1_000_000))
}

/// 只接受目前這 30 秒的驗證碼。
pub fn totp_is_valid(secret: &str, code: &str) -> bool {
    hotp(secret, now() as u64 / 30).is_some_and(|expected| same(&expected, code))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    // 期望值都由 Django（SECRET_KEY="test-secret"）產生。
    const SECRET: &str = "test-secret";
    const PASSWORD: &str = "pbkdf2_sha256$1$abc$def";

    #[test]
    fn session_hashes() {
        assert_eq!(session_hash(PASSWORD, 0, SECRET), "daf437d6b19b5ff004f520fe7c99ac026ecf594f08c6d62a02943738933147a4");
        assert_eq!(session_hash(PASSWORD, 3, SECRET), "3ed351698be0ae2913b7d99cd30f81558fb8d5f117be68efa9503ae4868d772f");
    }

    #[test]
    fn reads_what_django_signed() {
        let sessions = Signer::sessions(SECRET);
        let data = sessions.load(".eJyrVkpUslKKKTVJNUpBJpV0lJKUrAxrAZ17CVk:1xocE4:DNkHDMRCSPz2pFDg_gduHKZuQevWgKiuCOS_AJfLb30", None);
        assert_eq!(data, Some(json!({"a": "中中中", "b": 1})));
        let nonce = Signer::activation(SECRET).load("Im5vbmNlIg:1xocE4:D-9RlCvj_KsPnKaTq0Brk4VeNiYBhwVp5nVTAzfrDBE", None);
        assert_eq!(nonce, Some(json!("nonce")));
        let trust = Signer::trust(SECRET).load("W1siZiIsNV1d:azrBPWGvyxm8tjtZaTpFhZDHDHCgPxRuEnYWYPv82bM", None);
        assert_eq!(trust, Some(json!([["f", 5]])));
        let message = Signer::messages(SECRET).unsign("abc:1xiT6v:0TRjEzhaW6fK1FgyJ7UP6cHYf5Vep8oPiZW8LOFBw1c", None);
        assert_eq!(message.as_deref(), Some("abc"));
    }

    #[test]
    fn signed_values_round_trip_and_cannot_be_changed() {
        let signer = Signer::sessions(SECRET);
        for value in [json!({"a": "中😀\"\\"}), json!({"long": "x".repeat(500)})] {
            let signed = signer.dump(&value, true);
            assert_eq!(signer.load(&signed, Some(60)), Some(value));
            assert_eq!(signer.load(&format!("x{signed}"), None), None);
            assert_eq!(Signer::activation(SECRET).load(&signed, None), None);
        }
        assert_eq!(signer.sign_at("abc", 1_800_000_000).split(':').nth(1), Some("1xocE4"));
        let old = signer.sign_at(&URL_SAFE_NO_PAD.encode("1"), now() - 100);
        assert_eq!(signer.load(&old, Some(60)), None);
    }

    #[test]
    fn password_hash() {
        assert_eq!(pbkdf2("pässword", "salt", 1000), "zaPBw25cko7Ca8lZz1fxPhI2duvzpPRkKl9tLENcH14=");
    }

    #[test]
    fn reset_tokens() {
        let last_login = DateTime::parse_from_rfc3339("2026-01-02T03:04:05.000006Z").unwrap().to_utc();
        let id = uuid::Uuid::parse_str("12345678-1234-5678-1234-567812345678").unwrap();
        let subject = ResetSubject { id, password: PASSWORD, last_login: Some(last_login), email: "a@example.com", session_version: 3 };
        assert_eq!(reset_token_at(&subject, 800_000_000, SECRET), "d8ary8-e65ca64bdf5591757a841d798318d525");
        assert!(reset_token_is_valid(&subject, &reset_token(&subject, SECRET), SECRET));
        assert!(!reset_token_is_valid(&subject, &reset_token_at(&subject, now() - YEAR_2001 - 3601, SECRET), SECRET));
        assert!(!reset_token_is_valid(&subject, "d8ary8-e65ca64bdf5591757a841d798318d525", SECRET));
    }

    #[test]
    fn authenticator() {
        assert_eq!(recovery_verifier("ABCD2345", SECRET), "73b809f299e53de5cb20dbd335aec4e85b605327a573bb3311cc7fa52b2f3756");
        assert_eq!(hotp("JBSWY3DPEHPK3PXP", 58_000_000).as_deref(), Some("655327"));
        let cipher = Cipher::new(None, SECRET).unwrap();
        let django = "gAAAAABrM3dRcjMlJ15zXNswc_QfdG5dIdthd3wAddnsp6hMc1ls8Xs2JlnxanodN24t_Br60CnwQ2DEOX-yViSFhqByhdx9kA==";
        assert_eq!(cipher.decrypt(django).as_deref(), Some("SECRET"));
        assert_eq!(cipher.decrypt(&cipher.encrypt("中文")).as_deref(), Some("中文"));
        assert_eq!(Cipher::new(None, "other").unwrap().decrypt(django), None);
    }
}
