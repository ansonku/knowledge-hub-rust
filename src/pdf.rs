//! PDF 文件：檢查上傳的檔案，並逐頁抽出文字。對應 documents/pdf.py。
//!
//! 由 pdftotext（poppler）在另一個程式裡讀，時間、記憶體和輸出都有上限，壞掉或惡意的檔案不會拖垮網站。

use std::{
    fs::File,
    io::{self, Read, Seek},
    path::Path,
    process::{Command, ExitStatus, Stdio},
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};

use serde_json::json;

use crate::{text::normalize, web::Error};

/// 每一頁之間的分隔；符合處前面有幾個，就是第幾頁減一。
pub const PAGE_BREAK: char = '\u{c}';
const SECONDS: u64 = 30;
const MEMORY: u64 = 1024 * 1024 * 1024;
/// 2,700 頁的規格書不到 5 MB。
const MOST_TEXT: u64 = 32 * 1024 * 1024;

/// 一次只讀一份：每一份最多會用到上面那麼多記憶體，同時上傳的要排隊。
static TURN: Mutex<()> = Mutex::new(());

const INVALID: &str = "這不是有效的 PDF，或檔案已損壞。";
const LOCKED: &str = "這個 PDF 有密碼，請先移除密碼再上傳。";
const TOO_HEAVY: &str = "這個 PDF 太複雜，無法在時限內讀完。請拆成幾份再上傳。";

fn refuse<T>(text: &str) -> Result<T, Error> {
    Err(Error::Invalid(json!({ "file": text })))
}

/// 執行到結束；超過時間就停掉它，回傳 None。
fn run(command: &mut Command) -> io::Result<Option<ExitStatus>> {
    let mut child = command.spawn()?;
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        if started.elapsed() > Duration::from_secs(SECONDS) {
            child.kill()?;
            child.wait()?;
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// 文字和頁數。完全沒有文字（掃描檔）時，文字是空的。會花幾秒，要在 `files::work` 裡執行。
pub fn extract(path: &Path) -> Result<(String, i32), Error> {
    // 閱讀程式容許開頭有一點別的內容。
    let mut head = Vec::new();
    File::open(path)?.take(1024).read_to_end(&mut head)?;
    if !head.windows(5).any(|part| part == b"%PDF-") {
        return refuse(INVALID);
    }
    // 訊息也寫進檔案，寫得再多也不會卡住。
    let (mut output, mut errors) = (tempfile::tempfile()?, tempfile::tempfile()?);
    let limits = [format!("--as={MEMORY}"), format!("--fsize={MOST_TEXT}"), format!("--cpu={SECONDS}"), "--core=0".into()];
    let mut command = Command::new("/usr/bin/prlimit");
    command.args(limits).args(["pdftotext", "-enc", "UTF-8", "-eol", "unix"]).arg(path).arg("-");
    command.env_clear().env("PATH", "/usr/bin:/bin").env("LC_ALL", "C.UTF-8");
    command.stdin(Stdio::null()).stdout(output.try_clone()?).stderr(errors.try_clone()?);
    let turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
    let status = run(&mut command)?;
    drop(turn);
    let Some(status) = status else { return refuse(TOO_HEAVY) };
    if !status.success() {
        let mut said = Vec::new();
        errors.rewind()?;
        errors.read_to_end(&mut said)?;
        if String::from_utf8_lossy(&said).contains("ncorrect password") {
            return refuse(LOCKED);
        }
        eprintln!("pdftotext 沒有讀完：{status}");
        // 1 是打不開檔案；其他是超過上面的限制，或是讀這個檔案時當掉。
        return refuse(if status.code() == Some(1) { INVALID } else { TOO_HEAVY });
    }
    if output.metadata()?.len() >= MOST_TEXT {
        return refuse(TOO_HEAVY);
    }
    let mut raw = Vec::new();
    output.rewind()?;
    output.read_to_end(&mut raw)?;
    match pages_of(&String::from_utf8_lossy(&raw)) {
        Some(found) => Ok(found),
        None => refuse(INVALID),
    }
}

/// 每一頁的結尾都有分隔，沒有文字的頁也是。
fn pages_of(text: &str) -> Option<(String, i32)> {
    let (text, _) = text.rsplit_once(PAGE_BREAK)?;
    let pages: Vec<String> = text.split(PAGE_BREAK).map(normalize).collect();
    let count = pages.len() as i32;
    let has_text = pages.iter().any(|page| !page.is_empty());
    Some((if has_text { pages.join("\u{c}") } else { String::new() }, count))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_stay_apart() {
        assert_eq!(pages_of("one  two\n\u{c}\u{c}three\u{c}"), Some(("one two\u{c}\u{c}three".into(), 3)));
        assert_eq!(pages_of("\u{c}\n\u{c}"), Some((String::new(), 2)));
        assert_eq!(pages_of("no pages"), None);
    }
}
