//! 次數限制與用過一次就失效的東西。放在記憶體，重新啟動後歸零（Django 版放在資料庫快取）。

use std::{
    collections::HashMap,
    hash::Hash,
    sync::{Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// 來源太多時清掉過期的，記憶體才不會一直增加。
const MOST_KEYS: usize = 10_000;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// 一次的記號。
pub type Taken = Instant;

pub struct Limiter {
    most: usize,
    period: Duration,
    seen: Mutex<HashMap<String, Vec<Instant>>>,
}

impl Limiter {
    pub fn new(most: usize, period: Duration) -> Self {
        Limiter { most, period, seen: Mutex::new(HashMap::new()) }
    }

    /// 記下一次；超過時回傳還要等幾秒。
    pub fn check(&self, who: &str) -> Result<(), u64> {
        self.take(who).map(|_| ())
    }

    /// 同上，成功時回傳這一次的記號，之後可以用 `give_back` 取消。
    pub fn take(&self, who: &str) -> Result<Taken, u64> {
        let now = Instant::now();
        let mut seen = lock(&self.seen);
        if seen.len() > MOST_KEYS {
            seen.retain(|_, times| times.last().is_some_and(|&last| now.duration_since(last) < self.period));
        }
        let times = seen.entry(who.to_string()).or_default();
        times.retain(|&time| now.duration_since(time) < self.period);
        if times.len() >= self.most {
            return Err((self.period - now.duration_since(times[0])).as_secs_f64().ceil() as u64);
        }
        times.push(now);
        Ok(now)
    }

    pub fn give_back(&self, who: &str, taken: Taken) {
        if let Some(times) = lock(&self.seen).get_mut(who)
            && let Some(at) = times.iter().position(|&time| time == taken)
        {
            times.remove(at);
        }
    }

    pub fn clear(&self, who: &str) {
        lock(&self.seen).remove(who);
    }
}

/// 依時鐘的每一分鐘或每一小時計數，整點重新開始。
pub struct ClockLimiter {
    most: usize,
    period: Duration,
    /// 每個來源最近一段時間的編號，以及那一段的次數。
    seen: Mutex<HashMap<String, (u64, usize)>>,
}

impl ClockLimiter {
    pub fn new(most: usize, period: Duration) -> Self {
        ClockLimiter { most, period, seen: Mutex::new(HashMap::new()) }
    }

    /// 記下一次；回傳還在限制之內嗎。
    pub fn allows(&self, who: &str) -> bool {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        self.allows_in(who, now.as_secs() / self.period.as_secs())
    }

    fn allows_in(&self, who: &str, slot: u64) -> bool {
        let mut seen = lock(&self.seen);
        if seen.len() > MOST_KEYS {
            seen.retain(|_, (last, _)| *last == slot);
        }
        let entry = seen.entry(who.to_string()).or_default();
        if entry.0 != slot {
            *entry = (slot, 0);
        }
        entry.1 += 1;
        entry.1 <= self.most
    }
}

/// 帳號頁的限制，數字和 allauth 的預設相同。
pub struct Limits {
    pub login: Limiter,
    pub signup: Limiter,
    pub change_password: Limiter,
    pub reauthenticate: Limiter,
    pub reset_from_key: Limiter,
    reset_ip: Limiter,
    reset_email: Limiter,
    failed_ip: Limiter,
    failed_key: Limiter,
    /// 每個帳號每小時上傳幾次。
    pub images: Limiter,
    pub videos: Limiter,
    /// 每個位址每分鐘在公開站執行幾次 HTML 文件。
    pub html_runs: Limiter,
    /// 每小時最多清理一次沒有人使用的圖片和影片。
    pub cleanups: Limiter,
    pub setup_code: Counter,
    pub used_codes: Once<(uuid::Uuid, String)>,
    pub comments: Comments,
    pub connect: Connect,
    pub clips: Clips,
    /// 維護作業一次只能有一個。
    pub maintenance: tokio::sync::Mutex<()>,
}

/// AI 工具連線用的部分。
pub struct Connect {
    /// 每個位址每分鐘送出幾次同意頁、換幾次權杖。
    pub consent: ClockLimiter,
    pub token: ClockLimiter,
    /// 每個連線每小時寫幾次、讀幾次。
    pub writes: ClockLimiter,
    pub reads: ClockLimiter,
}

/// 網頁剪藏用的部分：每個連線每小時幾次。
pub struct Clips {
    pub reads: ClockLimiter,
    pub images: ClockLimiter,
    pub saves: ClockLimiter,
}

/// 留言用的部分。
pub struct Comments {
    /// 每個位址 10 分鐘內試幾次，不論對錯。
    pub tries: Limiter,
    /// 每位成員每分鐘幾則。
    pub members: Limiter,
    pub sent: Sent,
    pub used_tokens: Once<String>,
    /// 管理員剛做的操作，10 分鐘內可以復原。
    pub undo: Kept<(uuid::Uuid, String), crate::comment_review::Done>,
}

/// 每個位址一天內送出的留言；上限由管理員設定。
pub struct Sent(Mutex<HashMap<String, Vec<Instant>>>);

impl Sent {
    /// 最近 10 分鐘和最近一天各有幾則。
    pub fn counts(&self, who: &str) -> (usize, usize) {
        let within = |times: &[Instant], seconds| times.iter().filter(|at| at.elapsed() < Duration::from_secs(seconds)).count();
        lock(&self.0).get(who).map_or((0, 0), |times| (within(times, 600), within(times, 86400)))
    }

    pub fn record(&self, who: &str) {
        let mut seen = lock(&self.0);
        seen.retain(|_, times| {
            times.retain(|at| at.elapsed() < Duration::from_secs(86400));
            !times.is_empty()
        });
        seen.entry(who.to_string()).or_default().push(Instant::now());
    }
}

/// 保留一段時間的東西，只能拿走一次。
pub struct Kept<K, V> {
    period: Duration,
    items: Mutex<HashMap<K, (V, Instant)>>,
}

impl<K: Eq + Hash, V> Kept<K, V> {
    pub fn put(&self, key: K, value: V) {
        let mut items = lock(&self.items);
        items.retain(|_, (_, at)| at.elapsed() < self.period);
        items.insert(key, (value, Instant::now()));
    }

    pub fn take(&self, key: &K) -> Option<V> {
        lock(&self.items).remove(key).filter(|(_, at)| at.elapsed() < self.period).map(|(value, _)| value)
    }
}

/// 一次還沒確定成敗的登入。
pub struct Attempt {
    ip: String,
    key: String,
    taken: (Instant, Instant),
}

impl Limits {
    pub fn new() -> Self {
        let minute = Duration::from_secs(60);
        Limits {
            login: Limiter::new(30, minute),
            signup: Limiter::new(20, minute),
            change_password: Limiter::new(5, minute),
            reauthenticate: Limiter::new(10, minute),
            reset_from_key: Limiter::new(20, minute),
            reset_ip: Limiter::new(20, minute),
            reset_email: Limiter::new(5, minute),
            failed_ip: Limiter::new(10, minute),
            failed_key: Limiter::new(5, Duration::from_secs(300)),
            images: Limiter::new(120, minute * 60),
            videos: Limiter::new(30, minute * 60),
            html_runs: Limiter::new(20, minute),
            cleanups: Limiter::new(1, minute * 60),
            setup_code: Counter { period: Duration::from_secs(600), seen: Mutex::new(HashMap::new()) },
            used_codes: Once { period: Duration::from_secs(30), seen: Mutex::new(HashMap::new()) },
            maintenance: tokio::sync::Mutex::new(()),
            connect: Connect {
                consent: ClockLimiter::new(20, minute),
                token: ClockLimiter::new(60, minute),
                writes: ClockLimiter::new(120, minute * 60),
                reads: ClockLimiter::new(600, minute * 60),
            },
            clips: Clips {
                reads: ClockLimiter::new(600, minute * 60),
                images: ClockLimiter::new(2000, minute * 60),
                saves: ClockLimiter::new(120, minute * 60),
            },
            comments: Comments {
                tries: Limiter::new(30, minute * 10),
                members: Limiter::new(10, minute),
                sent: Sent(Mutex::default()),
                used_tokens: Once { period: minute * 120, seen: Mutex::new(HashMap::new()) },
                undo: Kept { period: minute * 10, items: Mutex::default() },
            },
        }
    }

    pub fn reset_password(&self, ip: &str, email: &str) -> bool {
        self.reset_ip.check(ip).is_ok() && self.reset_email.check(email).is_ok()
    }

    /// 猜密碼或驗證碼之前先記一次失敗；`None` 代表太多次了。
    pub fn attempt(&self, ip: &str, key: &str) -> Option<Attempt> {
        let taken = (self.failed_ip.take(ip).ok()?, self.failed_key.take(key).ok()?);
        Some(Attempt { ip: ip.into(), key: key.into(), taken })
    }

    /// 登入成功只取消這一次，其餘的失敗仍然算數，否則可以穿插成功的登入來猜別人的密碼。
    pub fn forgive(&self, attempt: Attempt) {
        self.failed_ip.give_back(&attempt.ip, attempt.taken.0);
        self.failed_key.give_back(&attempt.key, attempt.taken.1);
    }

    pub fn clear_attempts(&self, ip: &str, key: &str) {
        self.failed_ip.clear(ip);
        self.failed_key.clear(key);
    }
}

/// 連續錯誤的次數；每次錯誤都重新計時。
pub struct Counter {
    period: Duration,
    seen: Mutex<HashMap<String, (u32, Instant)>>,
}

impl Counter {
    pub fn get(&self, who: &str) -> u32 {
        lock(&self.seen).get(who).filter(|(_, at)| at.elapsed() < self.period).map_or(0, |&(count, _)| count)
    }

    pub fn add(&self, who: &str) -> u32 {
        let count = self.get(who) + 1;
        let mut seen = lock(&self.seen);
        if seen.len() > MOST_KEYS {
            seen.retain(|_, (_, at)| at.elapsed() < self.period);
        }
        seen.insert(who.to_string(), (count, Instant::now()));
        count
    }

    pub fn clear(&self, who: &str) {
        lock(&self.seen).remove(who);
    }
}

/// 只能用一次的東西，例如驗證碼。
pub struct Once<K> {
    period: Duration,
    seen: Mutex<HashMap<K, Instant>>,
}

impl<K: Eq + Hash> Once<K> {
    pub fn is_used(&self, key: &K) -> bool {
        lock(&self.seen).get(key).is_some_and(|at| at.elapsed() < self.period)
    }

    /// 第一次用回傳 true。
    pub fn first(&self, key: K) -> bool {
        let mut seen = lock(&self.seen);
        seen.retain(|_, at| at.elapsed() < self.period);
        seen.insert(key, Instant::now()).is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stops_one_source_only() {
        let limiter = Limiter::new(2, Duration::from_secs(60));
        assert!(limiter.check("a").is_ok() && limiter.check("a").is_ok());
        assert!(matches!(limiter.check("a"), Err(1..=60)));
        assert!(limiter.check("b").is_ok());
    }

    #[test]
    fn a_good_login_does_not_forgive_earlier_failures() {
        let limits = Limits::new();
        for _ in 0..4 {
            assert!(limits.attempt("ip", "a").is_some());
        }
        limits.forgive(limits.attempt("ip", "a").unwrap());
        assert!(limits.attempt("ip", "a").is_some());
        assert!(limits.attempt("other", "a").is_none());
        limits.clear_attempts("other", "a");
        assert!(limits.attempt("other", "a").is_some());
    }

    #[test]
    fn codes_work_once() {
        let limits = Limits::new();
        let user = uuid::Uuid::nil();
        assert!(limits.used_codes.first((user, "123456".into())));
        assert!(!limits.used_codes.first((user, "123456".into())));
        assert!(limits.used_codes.first((user, "654321".into())));
    }

    #[test]
    fn clock_limits_start_again_each_period() {
        let limiter = ClockLimiter::new(2, Duration::from_secs(60));
        assert_eq!([7, 7, 7, 8, 8, 8].map(|slot| limiter.allows_in("a", slot)), [true, true, false, true, true, false]);
        assert!(limiter.allows_in("b", 7));
    }
}
