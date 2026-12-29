//! 新密碼的規則，和 Django 的四個檢查器相同。

use std::{collections::HashMap, collections::HashSet, sync::LazyLock};

/// Django 附的常見密碼清單。
static COMMON: LazyLock<HashSet<&'static str>> =
    LazyLock::new(|| include_str!("../assets/common-passwords.txt").lines().map(str::trim).filter(|line| !line.is_empty()).collect());

pub const HELP: &str = "<ul><li>你的密碼不能與其他個人資訊太相近。</li><li>你的密碼必須包含至少 8 個字元。</li><li>你不能使用常見的密碼。</li><li>你的密碼不能全都是數字。</li></ul>";

/// 拿來比對的個人資料。
pub struct Person<'a> {
    pub username: &'a str,
    pub first_name: &'a str,
    pub last_name: &'a str,
    pub email: &'a str,
}

/// Python 的 SequenceMatcher.quick_ratio()：共同的字數，不管順序。
fn quick_ratio(a: &str, b: &str) -> f64 {
    let mut left: HashMap<char, i64> = HashMap::new();
    b.chars().for_each(|c| *left.entry(c).or_default() += 1);
    let mut same = 0;
    for c in a.chars() {
        if let Some(count) = left.get_mut(&c).filter(|count| **count > 0) {
            *count -= 1;
            same += 1;
        }
    }
    let total = a.chars().count() + b.chars().count();
    if total == 0 { 1.0 } else { 2.0 * f64::from(same) / total as f64 }
}

fn too_similar(password: &str, value: &str) -> bool {
    let (length, other) = (password.chars().count(), value.chars().count());
    // 長度差太多的不比，避免很長的密碼拖慢檢查。
    if length >= 10 * other && (other as f64) < 0.35 * length as f64 {
        return false;
    }
    quick_ratio(password, value) >= 0.7
}

/// 不合規則的原因；空的代表可以使用。
pub fn problems(password: &str, person: &Person) -> Vec<String> {
    let mut found = Vec::new();
    let lower = password.to_lowercase();
    let known = [("使用者名稱", person.username), ("名字", person.first_name), ("姓氏", person.last_name), ("email address", person.email)];
    let similar = known.iter().find(|(_, value)| {
        let value = value.to_lowercase();
        !value.is_empty()
            && (value.split(|c: char| !c.is_alphanumeric() && c != '_').any(|part| too_similar(&lower, part))
                || too_similar(&lower, &value))
    });
    if let Some((label, _)) = similar {
        found.push(format!("這個密碼與{label}太相近。"));
    }
    if password.chars().count() < 8 {
        found.push("密碼太短，必須至少 8 個字元。".into());
    }
    if COMMON.contains(lower.trim()) {
        found.push("這個密碼太常見了。".into());
    }
    if !password.is_empty() && password.chars().all(char::is_numeric) {
        found.push("這個密碼只包含數字。".into());
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_answers_as_django() {
        let person = Person { username: "rt-admin", first_name: "", last_name: "", email: "rt-viewer@example.com" };
        assert_eq!(problems("123", &person), ["密碼太短，必須至少 8 個字元。", "這個密碼太常見了。", "這個密碼只包含數字。"]);
        assert_eq!(problems("password", &person), ["這個密碼太常見了。"]);
        assert_eq!(problems("12345678", &person), ["這個密碼太常見了。", "這個密碼只包含數字。"]);
        assert_eq!(problems("rt-admin", &person), ["這個密碼與使用者名稱太相近。"]);
        assert_eq!(problems("example.com", &person), ["這個密碼與email address太相近。"]);
        assert!(problems("Rust-test-7391", &person).is_empty());
    }
}
