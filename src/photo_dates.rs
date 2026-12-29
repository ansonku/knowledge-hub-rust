//! 照片的拍攝時間。重新編碼會丟掉 EXIF，所以要先讀出來；GPS 位置、相機等其他內容一律不留。對應 photo_dates.py。

use std::{ops::RangeInclusive, sync::LazyLock};

use chrono::{DateTime, Duration, NaiveDate, NaiveDateTime, Utc};
use regex::Regex;

const EXIF_IFD: u16 = 0x8769;
/// 拍攝時間和它的時差；沒有時改用數位化的時間。
const TAGS: [(u16, u16); 2] = [(0x9003, 0x9011), (0x9004, 0x9012)];

static DATE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([0-9]{4}):([0-9]{2}):([0-9]{2})[ T]([0-9]{2}):([0-9]{2}):([0-9]{2})").expect("固定的規則"));
static OFFSET: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^([+-])([0-9]{2}):([0-9]{2})$").expect("固定的規則"));

/// EXIF 是一個小型的 TIFF：每個目錄列出標籤，內容放在別的位置。
struct Tiff<'a> {
    data: &'a [u8],
    is_little: bool,
}

impl<'a> Tiff<'a> {
    fn open(data: &'a [u8]) -> Option<(Self, usize)> {
        let data = data.strip_prefix(b"Exif\0\0").unwrap_or(data);
        let is_little = match data.get(..4)? {
            b"II*\0" => true,
            b"MM\0*" => false,
            _ => return None,
        };
        let tiff = Tiff { data, is_little };
        let first = tiff.long(4)?;
        Some((tiff, first))
    }

    fn short(&self, at: usize) -> Option<u16> {
        let bytes = self.data.get(at..at.checked_add(2)?)?.try_into().ok()?;
        Some(if self.is_little { u16::from_le_bytes(bytes) } else { u16::from_be_bytes(bytes) })
    }

    fn long(&self, at: usize) -> Option<usize> {
        let bytes = self.data.get(at..at.checked_add(4)?)?.try_into().ok()?;
        Some(if self.is_little { u32::from_le_bytes(bytes) } else { u32::from_be_bytes(bytes) } as usize)
    }

    /// 一個標籤在目錄裡的位置。
    fn find(&self, directory: usize, tag: u16) -> Option<usize> {
        let count = self.short(directory)?;
        (0..usize::from(count)).map(|n| directory + 2 + n * 12).find(|&at| self.short(at) == Some(tag))
    }

    /// 文字標籤的內容，前後的空白和 NUL 不算。
    fn text(&self, directory: usize, tag: u16) -> Option<String> {
        let at = self.find(directory, tag)?;
        // 2 是文字，1 和 7 是沒有說明格式的位元組。
        if !matches!(self.short(at + 2)?, 1 | 2 | 7) {
            return None;
        }
        let length = self.long(at + 4)?;
        let start = if length <= 4 { at + 8 } else { self.long(at + 8)? };
        let bytes = self.data.get(start..start.checked_add(length)?)?;
        let text: String = bytes.iter().filter(|byte| byte.is_ascii()).map(|&byte| char::from(byte)).collect();
        Some(text.trim_matches(['\0', ' ']).trim().to_string())
    }
}

fn parse_date(text: &str) -> Option<NaiveDateTime> {
    let found = DATE.captures(text)?;
    let part = |n: usize| found[n].parse::<u32>().ok();
    let seconds = part(6)?;
    // 閏秒和 0000:00:00 都不是有效的時間。
    NaiveDate::from_ymd_opt(part(1)? as i32, part(2)?, part(3)?)?.and_hms_opt(part(4)?, part(5)?, seconds)
}

/// 和 UTC 相差幾分鐘。
fn parse_offset(text: &str) -> Option<i16> {
    let found = OFFSET.captures(text)?;
    let (hours, minutes): (i16, i16) = (found[2].parse().ok()?, found[3].parse().ok()?);
    let total = hours * 60 + minutes;
    if minutes >= 60 || total > 14 * 60 {
        return None;
    }
    Some(if &found[1] == "-" { -total } else { total })
}

/// 相信的範圍：1900 年到現在。拍攝地的時鐘最多比 UTC 快 14 小時。
fn believable() -> RangeInclusive<NaiveDateTime> {
    let first = NaiveDate::from_ymd_opt(1900, 1, 1).and_then(|day| day.and_hms_opt(0, 0, 0)).expect("固定的日期");
    first..=Utc::now().naive_utc() + Duration::minutes(14 * 60 + 5)
}

/// 拍攝時間（當地的時鐘，存成 UTC 的樣子）和時差。
pub fn taken(exif: &[u8]) -> Option<(DateTime<Utc>, Option<i16>)> {
    let (tiff, first) = Tiff::open(exif)?;
    let details = tiff.long(tiff.find(first, EXIF_IFD)? + 8)?;
    let (moment, offset) = TAGS.iter().find_map(|&(date, offset)| Some((parse_date(&tiff.text(details, date)?)?, offset)))?;
    if !believable().contains(&moment) {
        return None;
    }
    Some((moment.and_utc(), tiff.text(details, offset).and_then(|text| parse_offset(&text))))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 只有一個 EXIF 目錄的最小內容。
    fn exif(tags: &[(u16, &str)]) -> Vec<u8> {
        let mut data = b"II*\0\x08\0\0\0\x01\0".to_vec();
        data.extend(EXIF_IFD.to_le_bytes());
        data.extend([4, 0, 1, 0, 0, 0, 26, 0, 0, 0, 0, 0, 0, 0]);
        let mut at = 26 + 2 + tags.len() * 12;
        data.extend((tags.len() as u16).to_le_bytes());
        for (tag, text) in tags {
            data.extend(tag.to_le_bytes());
            data.extend([2, 0]);
            data.extend((text.len() as u32).to_le_bytes());
            data.extend((at as u32).to_le_bytes());
            at += text.len();
        }
        tags.iter().for_each(|(_, text)| data.extend(text.bytes()));
        data
    }

    fn read(tags: &[(u16, &str)]) -> Option<(String, Option<i16>)> {
        taken(&exif(tags)).map(|(at, offset)| (at.format("%F %T").to_string(), offset))
    }

    #[test]
    fn original_time_comes_first() {
        let both = [(0x9003, "2024:05:06 07:08:09\0"), (0x9004, "2020:01:01 00:00:00\0"), (0x9011, "+08:00\0")];
        assert_eq!(read(&both), Some(("2024-05-06 07:08:09".into(), Some(480))));
        let spare = [(0x9003, "0000:00:00 00:00:00\0"), (0x9004, "2020:01:01 00:00:00\0"), (0x9012, "-03:30\0")];
        assert_eq!(read(&spare), Some(("2020-01-01 00:00:00".into(), Some(-210))));
    }

    #[test]
    fn unbelievable_times_are_dropped() {
        assert_eq!(read(&[(0x9003, "1899:12:31 23:59:59\0")]), None);
        assert_eq!(read(&[(0x9003, "2999:01:01 00:00:00\0")]), None);
        assert_eq!(read(&[(0x9003, "2024:01:01 00:00:00\0"), (0x9011, "+15:00\0")]), Some(("2024-01-01 00:00:00".into(), None)));
    }

    #[test]
    fn broken_data_is_ignored() {
        let whole = exif(&[(0x9003, "2024:05:06 07:08:09\0")]);
        for length in 0..whole.len() {
            assert_eq!(taken(&whole[..length]), None, "{length}");
        }
        assert_eq!(taken(b"II*\0\xff\xff\xff\xff"), None);
    }
}
